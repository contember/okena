//! Services a test environment runs (`docs/reference/test-environments.md`).
//!
//! They are ordinary Okena services of the checkout's project — a PTY each,
//! crash state, port detection and the sidebar's service list come for free —
//! except that they are not read from `okena.yaml`: the daemon plans them from
//! the checkout's `test_env:` and adds them here. Their names start with
//! [`okena_core::test_env::SERVICE_PREFIX`], which is how a reload of
//! `okena.yaml` knows to leave them alone.

use super::{ServiceCx, ServiceInstance, ServiceKind, ServiceManager, ServiceStatus};
use crate::config::ServiceDefinition;
use okena_core::test_env::SERVICE_PREFIX;

/// Whether `name` is a test environment's service.
pub fn is_test_env_service(name: &str) -> bool {
    name.starts_with(SERVICE_PREFIX)
}

impl ServiceManager {
    /// Replace the project's test-environment services with `definitions`
    /// and start them. A running one is restarted, since its command or
    /// variables may have changed. Errors when the project's services are not
    /// loaded (an unknown project, or one whose path is gone) or a name lacks
    /// the prefix.
    pub fn start_test_env_services(
        &mut self,
        project_id: &str,
        definitions: Vec<ServiceDefinition>,
        cx: &mut impl ServiceCx,
    ) -> Result<(), String> {
        let Some(project_path) = self.project_paths.get(project_id).cloned() else {
            return Err(format!(
                "the services of project {project_id} are not loaded"
            ));
        };
        if let Some(bad) = definitions.iter().find(|d| !is_test_env_service(&d.name)) {
            return Err(format!("`{}` is not a test environment service", bad.name));
        }
        let keep: Vec<&str> = definitions.iter().map(|d| d.name.as_str()).collect();
        let stale: Vec<String> = self
            .instances
            .keys()
            .filter(|(pid, name)| {
                pid == project_id && is_test_env_service(name) && !keep.contains(&name.as_str())
            })
            .map(|(_, name)| name.clone())
            .collect();
        self.remove_test_env_services(project_id, &stale, cx);

        for definition in definitions {
            let name = definition.name.clone();
            let key = (project_id.to_string(), name.clone());
            if self.instances.contains_key(&key) {
                self.stop_service(project_id, &name, cx);
            }
            match self.instances.get_mut(&key) {
                Some(instance) => {
                    instance.definition = definition;
                    instance.restart_count = 0;
                }
                None => {
                    self.instances.insert(
                        key,
                        ServiceInstance {
                            definition,
                            kind: ServiceKind::Okena,
                            status: ServiceStatus::Stopped,
                            terminal_id: None,
                            restart_count: 0,
                            detected_ports: Vec::new(),
                            is_extra: false,
                        },
                    );
                }
            }
            self.start_service(project_id, &name, &project_path, cx);
        }
        cx.notify();
        Ok(())
    }

    /// Stop the project's test-environment services and forget them. Names
    /// without the prefix are ignored, so this never touches an `okena.yaml`
    /// service.
    pub fn remove_test_env_services(
        &mut self,
        project_id: &str,
        names: &[String],
        cx: &mut impl ServiceCx,
    ) {
        for name in names.iter().filter(|n| is_test_env_service(n)) {
            let key = (project_id.to_string(), name.clone());
            if !self.instances.contains_key(&key) {
                continue;
            }
            self.stop_service(project_id, name, cx);
            self.port_detection_active.remove(&key);
            self.instances.remove(&key);
        }
        cx.notify();
    }

    /// The names of the project's test-environment services.
    pub fn test_env_service_names(&self, project_id: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .instances
            .keys()
            .filter(|(pid, name)| pid == project_id && is_test_env_service(name))
            .map(|(_, name)| name.clone())
            .collect();
        names.sort();
        names
    }
}
