use okena_core::worktree_setup::WorktreeSetup;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OkenaProjectConfig {
    #[serde(default)]
    pub services: Vec<ServiceDefinition>,
    #[serde(default)]
    pub docker_compose: Option<DockerComposeConfig>,
    /// What a new worktree of this repository is set up with
    /// (`docs/reference/worktrees.md`). Read from the main checkout's file.
    #[serde(default)]
    pub worktree_setup: WorktreeSetup,
    /// How to start a test environment of a checkout
    /// (`docs/reference/test-environments.md`). Read from the checkout's own
    /// file, so a branch can change it.
    #[serde(default)]
    pub test_env: Option<okena_core::test_env::TestEnvSpec>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DockerComposeConfig {
    /// Explicit compose file path (default: auto-detect)
    #[serde(default)]
    pub file: Option<String>,
    /// Set to false to disable Docker Compose integration (default: auto-detect)
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Filter to specific services (default: all)
    #[serde(default)]
    pub services: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceDefinition {
    pub name: String,
    pub command: String,
    #[serde(default = "default_cwd")]
    pub cwd: String,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default)]
    pub restart_on_crash: bool,
    #[serde(default = "default_restart_delay")]
    pub restart_delay_ms: u64,
}

/// Filesystem result prepared away from the service-manager reactor.
// Built once per config (re)load and consumed at once, so the size of
// `Loaded` (a whole `OkenaProjectConfig`, `test_env:` included) costs nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum PreparedProjectConfig {
    Missing,
    Loaded {
        config: Option<OkenaProjectConfig>,
        detected_compose_file: Option<String>,
    },
    Failed(String),
}

/// Probe and parse one project's service config without touching manager state.
pub fn prepare_project_config(project_path: &str) -> PreparedProjectConfig {
    if !Path::new(project_path).exists() {
        return PreparedProjectConfig::Missing;
    }
    match load_project_config(project_path) {
        Ok(config) => {
            let detect_compose = config
                .as_ref()
                .and_then(|config| config.docker_compose.as_ref())
                .is_none_or(|docker| docker.enabled != Some(false) && docker.file.is_none());
            let detected_compose_file = detect_compose
                .then(|| crate::docker_compose::detect_compose_file(project_path))
                .flatten();
            PreparedProjectConfig::Loaded {
                config,
                detected_compose_file,
            }
        }
        Err(error) => PreparedProjectConfig::Failed(error.to_string()),
    }
}

fn default_cwd() -> String {
    ".".to_string()
}

fn default_restart_delay() -> u64 {
    1000
}

/// Load project config from `{project_path}/okena.yaml`.
///
/// Returns `Ok(None)` if the file doesn't exist, `Err` on parse failure.
pub fn load_project_config(project_path: &str) -> crate::ServiceResult<Option<OkenaProjectConfig>> {
    use crate::error::ServiceError;

    let path = Path::new(project_path).join("okena.yaml");
    if !path.exists() {
        return Ok(None);
    }
    let content = std::fs::read_to_string(&path).map_err(|e| ServiceError::ReadError {
        path: path.display().to_string(),
        source: e,
    })?;
    let config: OkenaProjectConfig =
        serde_yaml_ng::from_str(&content).map_err(|e| ServiceError::ParseError {
            context: path.display().to_string(),
            detail: e.to_string(),
        })?;
    Ok(Some(config))
}

/// The `worktree_setup:` of the `okena.yaml` at `repo_root`. A missing file or
/// key is an empty setup; a file that does not parse is an error, so a typo is
/// reported instead of read as "nothing to set up".
pub fn load_worktree_setup(repo_root: &Path) -> Result<WorktreeSetup, String> {
    match load_project_config(&repo_root.to_string_lossy()) {
        Ok(config) => Ok(config.map(|config| config.worktree_setup).unwrap_or_default()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_setup_is_read_beside_services_and_defaults_to_empty() {
        let yaml = r#"
services:
  - name: web
    command: "npm run dev"
worktree_setup:
  copy: [".env"]
  symlink: ["node_modules"]
  ports:
    - name: web
      env: PORT
  secret_files:
    - vault: team
      item: api
      field: env
      dest: apps/api/.env
"#;
        let config: OkenaProjectConfig = serde_yaml_ng::from_str(yaml).unwrap();
        assert_eq!(config.services.len(), 1);
        assert_eq!(config.worktree_setup.copy, vec![".env".to_string()]);
        assert_eq!(config.worktree_setup.ports[0].env, "PORT");
        assert_eq!(config.worktree_setup.secret_files[0].dest, "apps/api/.env");
        assert!(config.worktree_setup.hardlink.is_empty());

        let bare: OkenaProjectConfig = serde_yaml_ng::from_str("services: []").unwrap();
        assert!(bare.worktree_setup.is_empty());
    }

    #[test]
    fn parse_minimal_config() {
        let yaml = r#"
services:
  - name: "Vite Dev"
    command: "npm run dev"
"#;
        let config: OkenaProjectConfig = serde_yaml_ng::from_str(yaml).unwrap();
        assert_eq!(config.services.len(), 1);
        assert_eq!(config.services[0].name, "Vite Dev");
        assert_eq!(config.services[0].command, "npm run dev");
        // Verify defaults
        assert_eq!(config.services[0].cwd, ".");
        assert!(!config.services[0].auto_start);
        assert!(!config.services[0].restart_on_crash);
        assert_eq!(config.services[0].restart_delay_ms, 1000);
        assert!(config.services[0].env.is_empty());
    }

    #[test]
    fn parse_full_config() {
        let yaml = r#"
services:
  - name: "Vite Dev"
    command: "npm run dev"
    cwd: "frontend"
    env:
      NODE_ENV: development
      PORT: "3000"
    auto_start: true
    restart_on_crash: true
    restart_delay_ms: 2000
"#;
        let config: OkenaProjectConfig = serde_yaml_ng::from_str(yaml).unwrap();
        assert_eq!(config.services.len(), 1);
        let svc = &config.services[0];
        assert_eq!(svc.name, "Vite Dev");
        assert_eq!(svc.command, "npm run dev");
        assert_eq!(svc.cwd, "frontend");
        assert_eq!(svc.env.get("NODE_ENV").unwrap(), "development");
        assert_eq!(svc.env.get("PORT").unwrap(), "3000");
        assert!(svc.auto_start);
        assert!(svc.restart_on_crash);
        assert_eq!(svc.restart_delay_ms, 2000);
    }

    #[test]
    fn parse_empty_services() {
        let yaml = "services: []\n";
        let config: OkenaProjectConfig = serde_yaml_ng::from_str(yaml).unwrap();
        assert!(config.services.is_empty());
    }

    #[test]
    fn parse_config_with_docker_compose() {
        let yaml = r#"
services:
  - name: "Vite Dev"
    command: "npm run dev"
docker_compose:
  file: "docker-compose.prod.yml"
  enabled: true
  services:
    - web
    - db
"#;
        let config: OkenaProjectConfig = serde_yaml_ng::from_str(yaml).unwrap();
        assert_eq!(config.services.len(), 1);
        let dc = config.docker_compose.unwrap();
        assert_eq!(dc.file.unwrap(), "docker-compose.prod.yml");
        assert_eq!(dc.enabled, Some(true));
        assert_eq!(dc.services, vec!["web", "db"]);
    }

    #[test]
    fn backward_compat_no_docker_compose() {
        let yaml = r#"
services:
  - name: "test"
    command: "echo hi"
"#;
        let config: OkenaProjectConfig = serde_yaml_ng::from_str(yaml).unwrap();
        assert!(config.docker_compose.is_none());
    }

    #[test]
    fn docker_compose_minimal() {
        let yaml = r#"
services: []
docker_compose: {}
"#;
        let config: OkenaProjectConfig = serde_yaml_ng::from_str(yaml).unwrap();
        let dc = config.docker_compose.unwrap();
        assert!(dc.file.is_none());
        assert!(dc.enabled.is_none());
        assert!(dc.services.is_empty());
    }

    #[test]
    fn default_values() {
        let yaml = r#"
services:
  - name: "test"
    command: "echo hi"
"#;
        let config: OkenaProjectConfig = serde_yaml_ng::from_str(yaml).unwrap();
        let svc = &config.services[0];
        assert_eq!(svc.cwd, ".");
        assert!(!svc.auto_start);
        assert!(!svc.restart_on_crash);
        assert_eq!(svc.restart_delay_ms, 1000);
    }

    /// The sample config in the docs parses, plans every mode and has
    /// no problems, so the doc cannot drift from the schema.
    #[test]
    fn the_example_sample_plans_every_mode() {
        use okena_core::test_env::{self, Vars};
        let yaml = include_str!("../../../docs/reference/examples/test-env-okena.yaml");
        let config: OkenaProjectConfig = serde_yaml_ng::from_str(yaml).expect("sample parses");
        let spec = config.test_env.expect("test_env");
        assert!(test_env::problems(&spec).is_empty(), "{:?}", test_env::problems(&spec));
        assert_eq!(test_env::backend_choices(&spec), ["local", "dev", "staging"]);
        assert_eq!(test_env::resolve_backend(&spec, None).as_deref(), Ok("dev"));
        assert_eq!(config.worktree_setup.symlink.len(), 1);

        let run = |backend: &str| {
            let ports = test_env::port_requests(&spec, backend)
                .into_iter()
                .enumerate()
                .map(|(i, (name, _))| (name, 41000 + i as u16))
                .collect();
            let vars = Vars {
                host: "localhost".into(),
                bind_host: "127.0.0.1".into(),
                backend: backend.into(),
                ports,
                custom: test_env::custom_vars(&spec, backend),
                ..Vars::default()
            };
            test_env::plan(&spec, &vars).expect("plans")
        };

        let staging = run("staging");
        let names: Vec<&str> = staging.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["api-proxy", "frontend"]);
        assert_eq!(staging[0].env["TARGET"], "https://staging.example.com");
        assert_eq!(staging[1].env["APP_PORT_BACKEND"], "41000");
        assert_eq!(
            staging[1].command,
            "npm run dev -- --port 41001 --strictPort --mode staging"
        );
        assert_eq!(staging[1].url.as_deref(), Some("http://localhost:41001"));

        let dev = run("dev");
        assert_eq!(dev[0].env["TARGET"], "https://dev.example.com");
        assert!(!dev[1].command.contains("--mode"));

        let local = run("local");
        let names: Vec<&str> = local.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["backend", "frontend"]);
        assert_eq!(local[0].env["PORT"], "41000");
        assert_eq!(local[0].env["APP_PORT_FRONTEND"], "41001");
        assert_eq!(local[1].env["APP_PORT_BACKEND"], "41000");
        assert_eq!(
            local[0].health.as_deref(),
            Some("http://127.0.0.1:41000/health")
        );
        let links = test_env::links_of(&local, "local");
        assert_eq!(
            links.iter().map(|l| l.label.as_str()).collect::<Vec<_>>(),
            ["API", "Web"]
        );
        // Every mode plans, every directory it names is in the repository.
        let found = test_env::validate(&spec, |_| true);
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(staging[0].health.as_deref(), Some("http://127.0.0.1:41000/health"));
        assert!(staging[0].url.is_none(), "the proxy is not a row");

        let preview = spec.preview.expect("preview");
        assert_eq!(preview.label.as_deref(), Some("preview"));
    }
}
