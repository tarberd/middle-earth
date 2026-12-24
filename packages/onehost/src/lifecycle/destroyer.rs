use std::time::Duration;

use crate::config::model::OnehostManifest;
use crate::domain::template::DomainTemplateEngine;
use crate::hypervisor::traits::{DomainState, Hypervisor, HypervisorError};
use crate::image::tag::ImagePathResolver;
use crate::lifecycle::{LifecycleError, find_primary_disk_path};
use crate::storage::QemuImgStorage;

const DEFAULT_SHUTDOWN_POLL_ATTEMPTS: usize = 30;
const DEFAULT_SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Options controlling domain destruction.
#[derive(Debug, Clone, Default)]
pub struct DestroyOptions {
    pub force: bool,
}

/// Destroyer handling safe deprovisioning of managed domain instances.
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

    /// Destroys a specified managed domain instance.
    pub fn destroy(
        &self,
        instance_name: &str,
        manifest: &OnehostManifest,
        options: &DestroyOptions,
    ) -> Result<(), LifecycleError> {
        let instance_configuration = manifest.instances.get(instance_name).ok_or_else(|| {
            LifecycleError::InstanceNotDeclared {
                instance_name: instance_name.to_string(),
            }
        })?;

        let effective_pool = instance_configuration.effective_pool(instance_name)?;
        let target_pool_directory = self.hypervisor.resolve_pool_path(effective_pool)?;

        // Resolve live attached OS disk before undefining so relocated overlays are also cleaned up
        let live_domain_info = match self.hypervisor.domain_info(instance_name) {
            Ok(info) => Ok(Some(info)),
            Err(HypervisorError::DomainNotFound { .. }) => Ok(None),
            Err(error) => Err(LifecycleError::from(error)),
        }?;

        let live_overlay_path = match live_domain_info {
            Some(_) => {
                let domain_xml = self.hypervisor.dump_xml(instance_name)?;
                let os_disk_target = DomainTemplateEngine::extract_os_disk_target(&domain_xml)?;
                let attached_devices = self.hypervisor.list_block_devices(instance_name)?;
                os_disk_target
                    .as_deref()
                    .and_then(|target| find_primary_disk_path(&attached_devices, target))
            }
            None => None,
        };

        // Stop active domain cleanly (or force-stop) and wait until confirmed shut off
        if let Some(domain_info) = live_domain_info {
            match domain_info.state {
                DomainState::Shutoff => {}
                DomainState::Paused if !options.force => {
                    return Err(LifecycleError::DomainShutdownFailed {
                        instance_name: instance_name.to_string(),
                        reason: "Domain is paused; resume it or pass --force to destroy"
                            .to_string(),
                    });
                }
                _ if options.force => {
                    self.hypervisor.destroy_domain(instance_name)?;
                }
                _ => {
                    self.hypervisor.shutdown_domain(instance_name)?;
                    self.wait_for_shutoff(instance_name)?;
                }
            }
        }

        // Undefine domain in Libvirt and clean up instance NVRAM (idempotent if already not defined)
        match self.hypervisor.undefine_domain(instance_name, true) {
            Ok(()) | Err(HypervisorError::DomainNotFound { .. }) => Ok(()),
            Err(error) => Err(error),
        }?;

        // Unlink the live attached overlay (or manifest-resolved overlay if domain was already undefined)
        let overlay_path = live_overlay_path.unwrap_or_else(|| {
            ImagePathResolver::resolve_instance_overlay_path(&target_pool_directory, instance_name)
        });
        self.storage.delete_image(&overlay_path)?;

        // Refresh storage pool volume inventory
        self.hypervisor.pool_refresh(effective_pool)?;

        Ok(())
    }

    fn wait_for_shutoff(&self, instance_name: &str) -> Result<(), LifecycleError> {
        let is_shutoff = (0..=self.shutdown_poll_attempts).try_fold(false, |done, attempt| {
            if done {
                return Ok(true);
            }
            if attempt > 0 && !self.shutdown_poll_interval.is_zero() {
                std::thread::sleep(self.shutdown_poll_interval);
            }
            match self.hypervisor.domain_info(instance_name) {
                Ok(info) if info.state == DomainState::Shutoff => Ok(true),
                Err(HypervisorError::DomainNotFound { .. }) => Ok(true),
                Ok(_) => Ok(false),
                Err(error) => Err(LifecycleError::from(error)),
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
