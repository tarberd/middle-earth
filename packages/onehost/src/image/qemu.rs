use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use thiserror::Error;

/// Optional `swtpm` TPM 2.0 emulator configuration attached alongside a headless QEMU run.
#[derive(Debug, Clone, Copy)]
pub struct SwtpmConfig<'a> {
    pub binary_path: &'a Path,
    pub state_directory: &'a Path,
    pub socket_path: &'a Path,
}

/// Typed errors produced while running headless QEMU or streaming child process output.
#[derive(Debug, Error)]
pub enum QemuRunnerError {
    #[error("TPM emulator (swtpm) failed: {details}")]
    SwtpmError { details: String },

    #[error("Headless QEMU VM failed with exit code {exit_code:?}: {stderr}")]
    ExecutionFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("Child process '{program}' did not expose piped {stream} stream")]
    StreamUnavailable {
        program: String,
        stream: &'static str,
    },

    #[error("Failed to read output stream from '{program}': {details}")]
    StreamReadFailed { program: String, details: String },

    #[error("I/O error during headless QEMU execution: {0}")]
    IoError(#[from] io::Error),
}

#[derive(Clone, Copy)]
enum AnsiSanitizerState {
    Normal,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

/// Pure sanitizer stripping ANSI CSI/OSC/ESC terminal reset sequences and control characters
/// from child/serial output lines so host terminal state cannot be corrupted.
pub fn sanitize_terminal_line(raw_line: &str) -> String {
    let (_, sanitized) = raw_line.chars().fold(
        (
            AnsiSanitizerState::Normal,
            String::with_capacity(raw_line.len()),
        ),
        |(state, mut buffer), character| match state {
            AnsiSanitizerState::Normal => match character {
                '\x1b' => (AnsiSanitizerState::Escape, buffer),
                '\r' => (AnsiSanitizerState::Normal, buffer),
                '\t' => {
                    buffer.push('\t');
                    (AnsiSanitizerState::Normal, buffer)
                }
                ch if !ch.is_control() => {
                    buffer.push(ch);
                    (AnsiSanitizerState::Normal, buffer)
                }
                _ => (AnsiSanitizerState::Normal, buffer),
            },
            AnsiSanitizerState::Escape => match character {
                '[' => (AnsiSanitizerState::Csi, buffer),
                ']' => (AnsiSanitizerState::Osc, buffer),
                ' '..='/' => (AnsiSanitizerState::Escape, buffer),
                _ => (AnsiSanitizerState::Normal, buffer),
            },
            AnsiSanitizerState::Csi => match character {
                '@'..='~' => (AnsiSanitizerState::Normal, buffer),
                _ => (AnsiSanitizerState::Csi, buffer),
            },
            AnsiSanitizerState::Osc => match character {
                '\x07' => (AnsiSanitizerState::Normal, buffer),
                '\x1b' => (AnsiSanitizerState::OscEscape, buffer),
                _ => (AnsiSanitizerState::Osc, buffer),
            },
            AnsiSanitizerState::OscEscape => match character {
                '\\' => (AnsiSanitizerState::Normal, buffer),
                _ => (AnsiSanitizerState::Osc, buffer),
            },
        },
    );
    sanitized
}

/// Streams lines from `reader` in real time to `writer`, tolerating arbitrary non-UTF-8 firmware
/// bytes via lossy UTF-8 decoding, sanitizing ANSI escapes, and prefixing each non-empty line with `prefix`.
pub fn stream_prefixed_serial<R: BufRead, W: Write>(
    mut reader: R,
    prefix: &str,
    writer: &mut W,
) -> io::Result<()> {
    std::iter::repeat_with(|| {
        let mut raw_bytes = Vec::new();
        reader
            .read_until(b'\n', &mut raw_bytes)
            .map(|bytes_read| (bytes_read > 0).then_some(raw_bytes))
    })
    .take_while(|entry| !matches!(entry, Ok(None)))
    .try_fold((), |(), entry| match entry {
        Ok(Some(raw_bytes)) => {
            let decoded = String::from_utf8_lossy(&raw_bytes);
            let trimmed = decoded.trim_end_matches('\n');
            let sanitized = sanitize_terminal_line(trimmed);
            if !sanitized.is_empty() {
                writeln!(writer, "{prefix} {sanitized}")?;
                writer.flush()?;
            }
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(io_error) => Err(io_error),
    })
}

/// Runs a subprocess while streaming sanitized stdout and stderr lines live to `progress_sink`,
/// returning `(ExitStatus, diagnostic_output)` (preferring stderr, falling back to stdout if stderr is empty).
pub fn run_streaming_command<W: Write + Send>(
    command: &mut Command,
    program_label: &str,
    line_prefix: &str,
    progress_sink: &mut W,
) -> Result<(ExitStatus, String), QemuRunnerError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| QemuRunnerError::StreamUnavailable {
            program: program_label.to_string(),
            stream: "stdout",
        })?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| QemuRunnerError::StreamUnavailable {
            program: program_label.to_string(),
            stream: "stderr",
        })?;

    let shared_sink = Mutex::new(progress_sink);
    let (stdout_result, stderr_result) =
        std::thread::scope(|scope| {
            let stderr_handle = scope.spawn(|| {
                stream_captured_lines(BufReader::new(stderr_pipe), line_prefix, &shared_sink)
                    .map_err(|io_error| QemuRunnerError::StreamReadFailed {
                        program: program_label.to_string(),
                        details: io_error.to_string(),
                    })
            });

            let stdout_outcome =
                stream_captured_lines(BufReader::new(stdout_pipe), line_prefix, &shared_sink)
                    .map_err(|io_error| QemuRunnerError::StreamReadFailed {
                        program: program_label.to_string(),
                        details: io_error.to_string(),
                    });

            let joined_stderr = match stderr_handle.join() {
                Ok(outcome) => outcome,
                Err(_) => Err(QemuRunnerError::StreamReadFailed {
                    program: program_label.to_string(),
                    details: "stderr reader thread terminated unexpectedly".to_string(),
                }),
            };

            (stdout_outcome, joined_stderr)
        });

    let exit_status = child.wait()?;
    let captured_stdout = stdout_result?;
    let captured_stderr = stderr_result?;
    let diagnostic_output = if captured_stderr.is_empty() {
        captured_stdout
    } else {
        captured_stderr
    };
    Ok((exit_status, diagnostic_output))
}

fn stream_captured_lines<R: BufRead, W: Write>(
    mut reader: R,
    line_prefix: &str,
    shared_sink: &Mutex<&mut W>,
) -> io::Result<String> {
    std::iter::repeat_with(|| {
        let mut raw_bytes = Vec::new();
        reader
            .read_until(b'\n', &mut raw_bytes)
            .map(|bytes_read| (bytes_read > 0).then_some(raw_bytes))
    })
    .take_while(|entry| !matches!(entry, Ok(None)))
    .try_fold(String::new(), |mut captured, entry| match entry {
        Ok(Some(raw_bytes)) => {
            let decoded = String::from_utf8_lossy(&raw_bytes);
            let trimmed = decoded.trim_end_matches('\n');
            let sanitized = sanitize_terminal_line(trimmed);
            if !sanitized.is_empty() {
                if !captured.is_empty() {
                    captured.push('\n');
                }
                captured.push_str(&sanitized);
                let mut sink_guard = shared_sink.lock().map_err(|_| {
                    io::Error::other("progress sink mutex poisoned during streaming")
                })?;
                writeln!(sink_guard, "{line_prefix} {sanitized}")?;
                sink_guard.flush()?;
            }
            Ok(captured)
        }
        Ok(None) => Ok(captured),
        Err(io_error) => Err(io_error),
    })
}

/// Pure argument builder attaching read-only CD-ROM drives across AHCI controllers,
/// starting at `start_port` on `ahci0` (e.g. `0` when all ports are CD-ROMs, or `1` when `ahci0.0` holds an AHCI disk).
pub fn build_ahci_cdrom_arguments(cdrom_paths: &[&Path], start_port: usize) -> Vec<String> {
    const PORTS_PER_AHCI_CONTROLLER: usize = 6;
    let total_ports = start_port + cdrom_paths.len();
    let controller_count = total_ports.div_ceil(PORTS_PER_AHCI_CONTROLLER);

    let controller_args = (0..controller_count).flat_map(|controller_index| {
        [
            "-device".to_string(),
            format!("ahci,id=ahci{controller_index}"),
        ]
    });

    let drive_and_device_args =
        cdrom_paths
            .iter()
            .enumerate()
            .flat_map(|(drive_index, iso_path)| {
                let absolute_port = start_port + drive_index;
                let controller_index = absolute_port / PORTS_PER_AHCI_CONTROLLER;
                let port_index = absolute_port % PORTS_PER_AHCI_CONTROLLER;
                [
                    "-drive".to_string(),
                    format!(
                        "id=cdrom-{drive_index},if=none,media=cdrom,readonly=on,file={}",
                        iso_path.display()
                    ),
                    "-device".to_string(),
                    format!(
                        "ide-cd,drive=cdrom-{drive_index},bus=ahci{controller_index}.{port_index}"
                    ),
                ]
            });

    controller_args.chain(drive_and_device_args).collect()
}

fn read_child_stderr(child: &mut Child) -> String {
    child
        .stderr
        .take()
        .map(|mut stderr_pipe| {
            let mut captured = String::new();
            drop(stderr_pipe.read_to_string(&mut captured));
            captured.trim().to_string()
        })
        .unwrap_or_default()
}

fn wait_for_swtpm_socket(
    swtpm_child: &mut Child,
    swtpm_socket_path: &Path,
) -> Result<(), QemuRunnerError> {
    const MAX_ATTEMPTS: usize = 200;
    const POLL_INTERVAL: Duration = Duration::from_millis(25);

    let socket_ready = (0..MAX_ATTEMPTS).try_fold(false, |ready, _| {
        if ready || std::fs::symlink_metadata(swtpm_socket_path).is_ok() {
            Ok(true)
        } else {
            match swtpm_child.try_wait() {
                Ok(Some(exit_status)) => {
                    let stderr_details = read_child_stderr(swtpm_child);
                    let detail_suffix = if stderr_details.is_empty() {
                        String::new()
                    } else {
                        format!(": {stderr_details}")
                    };
                    Err(QemuRunnerError::SwtpmError {
                        details: format!(
                            "swtpm exited prematurely with status {exit_status} before creating socket '{}'{}",
                            swtpm_socket_path.display(),
                            detail_suffix
                        ),
                    })
                }
                Ok(None) => {
                    std::thread::sleep(POLL_INTERVAL);
                    Ok(false)
                }
                Err(io_error) => Err(QemuRunnerError::SwtpmError {
                    details: format!("Failed to poll swtpm child status: {io_error}"),
                }),
            }
        }
    })?;

    socket_ready
        .then_some(())
        .ok_or_else(|| QemuRunnerError::SwtpmError {
            details: format!(
                "Timed out waiting for swtpm control socket '{}'",
                swtpm_socket_path.display()
            ),
        })
}

fn sleep_slices_or_finished(slice_count: usize, qemu_finished: &AtomicBool) -> bool {
    const SLICE: Duration = Duration::from_millis(20);
    (0..slice_count).all(|_| {
        if qemu_finished.load(Ordering::Acquire) {
            false
        } else {
            std::thread::sleep(SLICE);
            !qemu_finished.load(Ordering::Acquire)
        }
    })
}

fn send_initial_boot_keypresses(monitor_socket_path: &Path, qemu_finished: &AtomicBool) {
    const CONNECT_POLL_ATTEMPTS: usize = 150;
    const CONNECT_POLL_INTERVAL: Duration = Duration::from_millis(20);
    const INITIAL_WAIT_SLICES: usize = 50; // 1s
    const KEYPRESS_COUNT: usize = 5;
    const KEYPRESS_INTERVAL_SLICES: usize = 100; // 2s

    let connected_stream = (0..CONNECT_POLL_ATTEMPTS).find_map(|_| {
        if qemu_finished.load(Ordering::Acquire) {
            None
        } else {
            match UnixStream::connect(monitor_socket_path) {
                Ok(stream) => Some(stream),
                Err(_) => {
                    std::thread::sleep(CONNECT_POLL_INTERVAL);
                    None
                }
            }
        }
    });

    if let Some(mut stream) = connected_stream
        && sleep_slices_or_finished(INITIAL_WAIT_SLICES, qemu_finished)
    {
        let sent_keypresses = (0..KEYPRESS_COUNT).try_fold(0usize, |sent, attempt| {
            if qemu_finished.load(Ordering::Acquire) {
                Err(sent)
            } else {
                match stream
                    .write_all(b"sendkey ret\n")
                    .and_then(|()| stream.flush())
                {
                    Ok(()) => {
                        let next_sent = sent + 1;
                        sleep_slices_or_finished(KEYPRESS_INTERVAL_SLICES, qemu_finished)
                            .then_some(next_sent)
                            .ok_or(next_sent)
                    }
                    Err(write_error) => {
                        tracing::debug!(
                            error = %write_error,
                            attempt,
                            "Failed to send UEFI boot keypress over QEMU monitor socket"
                        );
                        Err(sent)
                    }
                }
            }
        });
        tracing::debug!(
            sent_keypresses = sent_keypresses.unwrap_or_else(|sent| sent),
            "Completed initial UEFI boot keypress sequence"
        );
    }
}

/// Executes a headless QEMU VM with optional background `swtpm`, automated UEFI boot keypresses
/// over `monitor_socket_path`, and real-time sanitized `COM1` serial streaming prefixed with `serial_prefix`.
pub fn execute_headless_qemu<W: Write>(
    qemu_binary_path: &Path,
    qemu_arguments: &[String],
    monitor_socket_path: &Path,
    serial_prefix: &str,
    swtpm_config: Option<SwtpmConfig<'_>>,
    serial_sink: &mut W,
) -> Result<(), QemuRunnerError> {
    let mut swtpm_child = match swtpm_config {
        Some(swtpm) => {
            std::fs::create_dir_all(swtpm.state_directory)?;
            let swtpm_state_arg = format!("dir={}", swtpm.state_directory.display());
            let swtpm_ctrl_arg = format!("type=unixio,path={}", swtpm.socket_path.display());

            let child = Command::new(swtpm.binary_path)
                .args([
                    "socket",
                    "--tpmstate",
                    &swtpm_state_arg,
                    "--ctrl",
                    &swtpm_ctrl_arg,
                    "--tpm2",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|io_error| QemuRunnerError::SwtpmError {
                    details: format!(
                        "Failed to spawn swtpm binary '{}': {io_error}",
                        swtpm.binary_path.display()
                    ),
                })?;
            Some((child, swtpm.socket_path))
        }
        None => None,
    };

    let qemu_execution_result = (|| -> Result<(ExitStatus, String), QemuRunnerError> {
        if let Some((ref mut child, socket_path)) = swtpm_child {
            wait_for_swtpm_socket(child, socket_path)?;
        }

        let mut qemu_child = Command::new(qemu_binary_path)
            .args(qemu_arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdout_pipe =
            qemu_child
                .stdout
                .take()
                .ok_or_else(|| QemuRunnerError::StreamUnavailable {
                    program: "qemu".to_string(),
                    stream: "stdout",
                })?;
        let mut stderr_pipe =
            qemu_child
                .stderr
                .take()
                .ok_or_else(|| QemuRunnerError::StreamUnavailable {
                    program: "qemu".to_string(),
                    stream: "stderr",
                })?;

        let qemu_finished = AtomicBool::new(false);
        let (serial_result, stderr_result) = std::thread::scope(|scope| {
            let stderr_handle = scope.spawn(move || {
                let mut captured = String::new();
                stderr_pipe
                    .read_to_string(&mut captured)
                    .map(|_| captured)
                    .map_err(|io_error| QemuRunnerError::StreamReadFailed {
                        program: "qemu".to_string(),
                        details: io_error.to_string(),
                    })
            });

            let boot_keypress_handle = scope.spawn(|| {
                send_initial_boot_keypresses(monitor_socket_path, &qemu_finished);
            });

            let stream_outcome =
                stream_prefixed_serial(BufReader::new(stdout_pipe), serial_prefix, serial_sink)
                    .map_err(QemuRunnerError::IoError);

            qemu_finished.store(true, Ordering::Release);
            drop(boot_keypress_handle.join());

            let joined_stderr = match stderr_handle.join() {
                Ok(read_outcome) => read_outcome,
                Err(_) => Err(QemuRunnerError::StreamReadFailed {
                    program: "qemu".to_string(),
                    details: "QEMU stderr reader thread terminated unexpectedly".to_string(),
                }),
            };

            (stream_outcome, joined_stderr)
        });

        let exit_status = qemu_child.wait()?;
        serial_result?;
        let stderr_text = stderr_result?;
        Ok((exit_status, stderr_text))
    })();

    if let Some((mut child, _)) = swtpm_child {
        if let Err(kill_error) = child.kill() {
            tracing::debug!(error = %kill_error, "Failed to kill swtpm child process");
        }
        if let Err(wait_error) = child.wait() {
            tracing::debug!(error = %wait_error, "Failed to wait for swtpm child process");
        }
    }

    let (exit_status, stderr_text) = qemu_execution_result?;

    (exit_status.success())
        .then_some(())
        .ok_or_else(|| QemuRunnerError::ExecutionFailed {
            exit_code: exit_status.code(),
            stderr: stderr_text,
        })
}
