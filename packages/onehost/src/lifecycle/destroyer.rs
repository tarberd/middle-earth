use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::model::OnehostManifest;
use crate::hypervisor::traits::{DomainState, Hypervisor, HypervisorError};
use crate::image::tag::ImagePathResolver;
use crate::lifecycle::LifecycleError;
use crate::lifecycle::state::{ObservedInstanceState, observe_instance};
use crate::lifecycle::transitions::deprovision_shutoff_domain;
use crate::storage::QemuImgStorage;

const DEFAULT_SHUTDOWN_POLL_ATTEMPTS: usize = 30;
const DEFAULT_SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Options controlling domain destruction.
#[derive(Debug, Clone, Default)]
pub struct DestroyOptions {
    pub force: bool,
}

/// Destroyer handling safe deprovisioning of declared instances and managed Orphan Domains.
pub struct DomainLifecycleDestroyer<'a, H: Hypervisor> {
    pub hypervisor: &'a H,
    pub storage: &'a QemuImgStorage,
    pub shutdown_poll_attempts: usize,
    pub shutdown_poll_interval: Duration,
}

impl<'a, H: Hypervisor> DomainLifecycleDestroyer<'a, H> {
    /// Creates a new DomainLifecycleDestroyer.
    pub fn new(hypervisor: &'a H, storage: &'a QemuImgStorage) -> Self {
        Self {
            hypervisor,
            storage,
            shutdown_poll_attempts: DEFAULT_SHUTDOWN_POLL_ATTEMPTS,
            shutdown_poll_interval: DEFAULT_SHUTDOWN_POLL_INTERVAL,
        }
    }

    /// Functional builder: configures bounded shutdown polling behavior (useful for tests).
    pub fn with_shutdown_polling(self, attempts: usize, interval: Duration) -> Self {
        Self {
            shutdown_poll_attempts: attempts,
            shutdown_poll_interval: interval,
            ..self
        }
    }

    /// Destroys a declared instance or a managed Orphan Domain, sharing the canonical
    /// deprovisioning primitive with `apply` (`OrphanState::delete`).
    pub fn destroy(
        &self,
        instance_name: &str,
        manifest: &OnehostManifest,
        options: &DestroyOptions,
    ) -> Result<(), LifecycleError> {
        let declared_pool: Option<String> = match manifest.instances.get(instance_name) {
            Some(cfg) => Some(cfg.effective_pool(instance_name)?.to_string()),
            None => None,
        };

        let observed_state = observe_instance(self.hypervisor, self.storage, instance_name)?;
        let (live_domain_info, live_overlay_path) = match observed_state {
            ObservedInstanceState::Absent => declared_pool
                .is_some()
                .then_some((None, None))
                .ok_or_else(|| LifecycleError::InstanceNotDeclared {
                    instance_name: instance_name.to_string(),
                }),
            ObservedInstanceState::Defined(domain) => domain
                .is_managed
                .then(|| {
                    let primary_disk = domain.primary_disk_path();
                    (Some(domain.info), primary_disk)
                })
                .ok_or_else(|| LifecycleError::UnmanagedDomainConflict {
                    instance_name: instance_name.to_string(),
                }),
        }?;

        // Stop active domain cleanly (or force-stop) and wait until confirmed shut off
        if let Some(domain_info) = live_domain_info {
            match domain_info.state {
                DomainState::Shutoff => Ok(()),
                DomainState::Paused if !options.force => {
                    Err(LifecycleError::DomainShutdownFailed {
                        instance_name: instance_name.to_string(),
                        reason: "Domain is paused; resume it or pass --force to destroy"
                            .to_string(),
                    })
                }
                _ if options.force => self
                    .hypervisor
                    .destroy_domain(instance_name)
                    .map_err(LifecycleError::from),
                _ => {
                    self.hypervisor.shutdown_domain(instance_name)?;
                    self.wait_for_shutoff(instance_name)
                }
            }?;
        }

        // Resolve overlay path (preferring live attached OS disk, falling back to declared pool path)
        let declared_overlay_path: Option<PathBuf> = declared_pool
            .as_deref()
            .map(|pool_name| {
                self.hypervisor
                    .resolve_pool_path(pool_name)
                    .map(|pool_dir| {
                        ImagePathResolver::resolve_instance_overlay_path(&pool_dir, instance_name)
                    })
            })
            .transpose()?;

        let overlay_path = live_overlay_path.or(declared_overlay_path);

        // Refresh every affected storage pool (live overlay's actual pool + declared pool if distinct)
        let live_pool: Option<String> = overlay_path
            .as_deref()
            .and_then(Path::parent)
            .map(|directory| self.hypervisor.resolve_pool_name_by_path(directory))
            .transpose()?
            .flatten();

        let overlays: Vec<&Path> = overlay_path.as_deref().into_iter().collect();
        let pools_to_refresh: BTreeSet<&str> = live_pool
            .as_deref()
            .into_iter()
            .chain(declared_pool.as_deref())
            .collect();

        deprovision_shutoff_domain(
            self.hypervisor,
            self.storage,
            instance_name,
            &overlays,
            &pools_to_refresh,
        )
        .map(|_| ())
    }

    fn wait_for_shutoff(&self, instance_name: &str) -> Result<(), LifecycleError> {
        let is_shutoff = (0..=self.shutdown_poll_attempts).try_fold(false, |done, attempt| {
            if done {
                Ok(true)
            } else {
                if attempt > 0 && !self.shutdown_poll_interval.is_zero() {
                    std::thread::sleep(self.shutdown_poll_interval);
                }
                match self.hypervisor.domain_info(instance_name) {
                    Ok(info) if info.state == DomainState::Shutoff => Ok(true),
                    Err(HypervisorError::DomainNotFound { .. }) => Ok(true),
                    Ok(_) => Ok(false),
                    Err(error) => Err(LifecycleError::from(error)),
                }
            }
        })?;

        is_shutoff
            .then_some(())
            .ok_or_else(|| LifecycleError::DomainShutdownFailed {
                instance_name: instance_name.to_string(),
                reason: "Timed out waiting for graceful shutdown; retry with --force".to_string(),
            })
    }
}
