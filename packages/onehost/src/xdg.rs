use std::path::PathBuf;
use thiserror::Error;

/// Enumerates all errors that can occur during XDG base directory resolution.
#[derive(Debug, Error)]
pub enum XdgDirectoryResolutionError {
    #[error(
        "Environment variable '{variable_name}' must be an absolute path, but got relative path: {provided_path}"
    )]
    RelativePathNotAllowed {
        variable_name: String,
        provided_path: PathBuf,
    },

    #[error(
        "Cannot resolve fallback for '{fallback_target}': the $HOME environment variable is not set"
    )]
    MissingHomeDirectory { fallback_target: String },
}

/// Type alias for environment lookup functions facilitating hermetic unit testing.
pub type EnvironmentLookup = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Resolves standard XDG Base Directories according to the FreeDesktop.org specification,
/// providing application-scoped subdirectories for `onehost` with zero implicit or ambiguous defaults.
pub struct XdgBaseDirectories {
    environment_lookup: EnvironmentLookup,
}

impl std::fmt::Debug for XdgBaseDirectories {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("XdgBaseDirectories")
            .finish_non_exhaustive()
    }
}

impl XdgBaseDirectories {
    /// Constructs a resolver that reads directly from the live process environment.
    pub fn from_process_environment() -> Self {
        Self {
            environment_lookup: Box::new(|variable_name| std::env::var(variable_name).ok()),
        }
    }

    /// Constructs a resolver using a custom environment lookup closure, facilitating hermetic unit testing.
    pub fn from_environment_lookup<F>(lookup_function: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Send + Sync + 'static,
    {
        Self {
            environment_lookup: Box::new(lookup_function),
        }
    }

    /// Looks up an environment variable using this resolver's configured lookup strategy.
    pub fn lookup_variable(&self, variable_name: &str) -> Option<String> {
        (self.environment_lookup)(variable_name)
    }

    /// Resolves `$XDG_CONFIG_HOME`, falling back to `$HOME/.config` if unset.
    pub fn configuration_home(&self) -> Result<PathBuf, XdgDirectoryResolutionError> {
        self.resolve_directory_with_fallback("XDG_CONFIG_HOME", ".config")
    }

    /// Resolves `$XDG_CACHE_HOME`, falling back to `$HOME/.cache` if unset.
    pub fn cache_home(&self) -> Result<PathBuf, XdgDirectoryResolutionError> {
        self.resolve_directory_with_fallback("XDG_CACHE_HOME", ".cache")
    }

    /// Returns the application configuration directory: `$XDG_CONFIG_HOME/onehost`.
    pub fn onehost_configuration_directory(&self) -> Result<PathBuf, XdgDirectoryResolutionError> {
        self.configuration_home()
            .map(|directory| directory.join("onehost"))
    }

    /// Returns the application cache directory: `$XDG_CACHE_HOME/onehost`.
    pub fn onehost_cache_directory(&self) -> Result<PathBuf, XdgDirectoryResolutionError> {
        self.cache_home().map(|directory| directory.join("onehost"))
    }

    fn resolve_directory_with_fallback(
        &self,
        environment_variable_name: &str,
        fallback_relative_path: &str,
    ) -> Result<PathBuf, XdgDirectoryResolutionError> {
        (self.environment_lookup)(environment_variable_name)
            .map(|raw_value| validate_absolute_path(environment_variable_name, raw_value))
            .unwrap_or_else(|| {
                (self.environment_lookup)("HOME")
                    .ok_or_else(|| XdgDirectoryResolutionError::MissingHomeDirectory {
                        fallback_target: fallback_relative_path.to_string(),
                    })
                    .and_then(|home_value| validate_absolute_path("HOME", home_value))
                    .map(|home_path| home_path.join(fallback_relative_path))
            })
    }
}

fn validate_absolute_path(
    variable_name: &str,
    raw_value: String,
) -> Result<PathBuf, XdgDirectoryResolutionError> {
    let path = PathBuf::from(raw_value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(XdgDirectoryResolutionError::RelativePathNotAllowed {
            variable_name: variable_name.to_string(),
            provided_path: path,
        })
    }
}
