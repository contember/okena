use crate::resolve;
use crate::{api_action, api_get, discover_server, ensure_token};
use okena_core::api::{ApiProject, StateResponse};
use okena_remote_server::auth::{generate_pairing_code, pair_code_path};

/// The agent skill, embedded so `skill show`/`install` always match this build.
const SKILL_MD: &str = include_str!("skill.md");

/// Prefix of the completion marker `run --wait` appends to detect command end.
/// Carried in one place so the emit, detect and strip steps can't drift.
const MARKER_PREFIX: &str = "OKENADONE_";

pub fn cli_pair() -> i32 {
    let code = generate_pairing_code();
    let path = pair_code_path();

    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        eprintln!("Failed to create config directory: {e}");
        return 1;
    }

    if let Err(e) = std::fs::write(&path, &code) {
        eprintln!("Failed to write pairing code: {e}");
        return 1;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        if let Err(e) = std::fs::set_permissions(&path, perms) {
            eprintln!("Warning: failed to set file permissions: {e}");
        }
    }

    println!("{code}");

    // Show the TLS cert fingerprint (if the server has a persisted cert) so the
    // host can read it out for the connecting client to verify out-of-band.
    // Goes to stderr to keep stdout a clean, pipeable pairing code.
    if let Some(fp) =
        okena_remote_server::tls::read_fingerprint(&okena_workspace::persistence::config_dir())
    {
        eprintln!(
            "TLS certificate fingerprint (SHA-256) — verify it matches the connecting client:"
        );
        eprintln!(
            "  {}",
            okena_transport::client::tls::format_fingerprint(&fp)
        );
    }
    eprintln!("Expires in 60s — run `okena pair` again for a fresh code.");
    0
}

pub fn cli_health(json_mode: bool) -> i32 {
    let server = match discover_server() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let (client, url) = match server.client_and_url("/health") {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let resp = match client
        .get(&url)
        .timeout(std::time::Duration::from_secs(5))
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Failed to connect: {e}");
            return 1;
        }
    };

    let body = match resp.text() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Failed to read response: {e}");
            return 1;
        }
    };

    if json_mode {
        println!("{body}");
    } else if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
        // tab-separated: status version uptime
        println!(
            "{}\t{}\t{}",
            v.get("status")
                .and_then(|s| s.as_str())
                .unwrap_or("unknown"),
            v.get("version")
                .and_then(|s| s.as_str())
                .unwrap_or("unknown"),
            v.get("uptime_secs").and_then(|s| s.as_u64()).unwrap_or(0),
        );
    } else {
        println!("{body}");
    }
    0
}

pub fn cli_state() -> i32 {
    // state always outputs JSON (it's the raw API response)
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    match api_get("/v1/state", &token) {
        Ok(body) => {
            println!("{body}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// `okena usage [--json]`
pub fn cli_usage(json_mode: bool) -> i32 {
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let body = match api_get("/v1/usage", &token) {
        Ok(body) => body,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if json_mode {
        println!("{body}");
        return 0;
    }
    let usage: okena_core::api::ApiUsage = match serde_json::from_str(&body) {
        Ok(usage) => usage,
        Err(e) => {
            eprintln!("Invalid usage response: {e}");
            return 1;
        }
    };
    let now_ms = (okena_agent_usage::now_epoch() * 1000.0) as i64;
    for line in usage_lines(&usage, now_ms) {
        println!("{line}");
    }
    0
}

/// `okena ai accounts [--json]`
pub fn cli_ai_accounts(json_mode: bool) -> i32 {
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let request = okena_core::api::ActionRequest::AiProxy {
        request: okena_core::ai_proxy::AiProxyCommand::Status,
    };
    let body = match serde_json::to_string(&request) {
        Ok(body) => body,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let reply = match api_action(&token, &body) {
        Ok(reply) => reply,
        Err(e) => {
            eprintln!("{e}");
            return action_error_exit_code(&e);
        }
    };
    let state: okena_core::ai_proxy::AiProxyState = match serde_json::from_str(&reply) {
        Ok(state) => state,
        Err(e) => {
            eprintln!("Invalid AI proxy response: {e}");
            return 1;
        }
    };
    let Some(status) = state.status else {
        eprintln!(
            "AI proxy unavailable: {}",
            state.failure.as_deref().unwrap_or("no status")
        );
        return 1;
    };
    let now_ms = (okena_agent_usage::now_epoch() * 1000.0) as i64;
    if json_mode {
        let accounts: Vec<_> = status
            .accounts
            .iter()
            .map(|account| ai_account_json(account, now_ms))
            .collect();
        println!("{}", serde_json::Value::Array(accounts));
    } else {
        for account in &status.accounts {
            println!("{}", ai_account_line(account, now_ms));
        }
    }
    0
}

fn ai_account_line(account: &okena_core::ai_proxy::AiAccount, now_ms: i64) -> String {
    let seconds = |ms: Option<i64>| ms.map(|ms| (ms / 1000).to_string()).unwrap_or_default();
    // Labels are free text: keep each account on one line with its columns.
    let field = |text: &str| text.replace(['\t', '\n', '\r'], " ");
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}",
        account.id,
        field(&account.label),
        field(account.email.as_deref().unwrap_or("")),
        seconds(account.logged_in_ms),
        seconds(account.refreshed_ms),
        account.login_state(now_ms).as_str()
    )
}

fn ai_account_json(account: &okena_core::ai_proxy::AiAccount, now_ms: i64) -> serde_json::Value {
    serde_json::json!({
        "id": account.id,
        "label": account.label,
        "email": account.email,
        "logged_in_ms": account.logged_in_ms,
        "refreshed_ms": account.refreshed_ms,
        "login_age_days": account.login_age_days(now_ms),
        "state": account.login_state(now_ms).as_str(),
    })
}

fn usage_lines(usage: &okena_core::api::ApiUsage, now_ms: i64) -> Vec<String> {
    let status_name = |status| {
        serde_json::to_value(status)
            .ok()
            .and_then(|v| v.as_str().map(ToOwned::to_owned))
            .unwrap_or_default()
    };
    let mut lines = Vec::new();
    for provider in &usage.providers {
        // While a pool is published, the login's own windows are not the
        // ones its terminals use.
        if let Some(pool) = &provider.pool {
            lines.extend(pool_lines(provider.provider, pool, now_ms));
            continue;
        }
        let status = status_name(provider.status);
        if provider.windows.is_empty() {
            lines.push(format!(
                "{}\t{}\t{}",
                provider.provider.as_str(),
                status,
                provider.error.as_deref().unwrap_or("")
            ));
            continue;
        }
        for window in &provider.windows {
            let reset = window
                .reset_at
                .map(|at| format!("{}", at.round() as i64))
                .unwrap_or_default();
            lines.push(format!(
                "{}\t{}\t{}\t{:.0}\t{}",
                provider.provider.as_str(),
                status,
                window.id,
                window.used_percent,
                reset
            ));
        }
    }
    lines
}

fn pool_lines(
    provider: okena_core::api::ApiUsageProvider,
    pool: &okena_core::api::ApiPool,
    now_ms: i64,
) -> Vec<String> {
    use okena_agent_usage::pool_text;
    use okena_core::api::ApiUsageWindowKind;
    let provider = provider.as_str();
    let mut lines = vec![format!(
        "{provider}\tpool\ttoday\t{}",
        pool_text::today(pool.today.left)
    )];
    if let Some(nonstop) = pool_text::nonstop(&pool.nonstop, now_ms) {
        lines.push(format!("{provider}\tpool\tnonstop\t{nonstop}"));
    }
    for account in &pool.accounts {
        let used_percent = |kind| {
            account
                .windows
                .iter()
                .find(|window| window.kind == kind)
                .map(|window| format!("{:.0}", window.used_percent))
                .unwrap_or_default()
        };
        let blocked_until = account
            .blocked_until
            .map(|at| format!("{}", at.round() as i64))
            .unwrap_or_default();
        lines.push(format!(
            "{provider}\taccount\t{}\t{}\t{}\t{}\t{}\t{}",
            account.label,
            account.tier.as_deref().unwrap_or(""),
            used_percent(ApiUsageWindowKind::FiveHour),
            used_percent(ApiUsageWindowKind::Weekly),
            account.blocked.as_deref().unwrap_or(""),
            blocked_until
        ));
    }
    lines
}

pub fn cli_action(json: &str) -> i32 {
    if serde_json::from_str::<serde_json::Value>(json).is_err() {
        eprintln!("Invalid JSON: {json}");
        return 1;
    }

    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    match api_action(&token, json) {
        Ok(body) => {
            if !body.is_empty() {
                println!("{body}");
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            action_error_exit_code(&e)
        }
    }
}

/// `okena services [--json] [project]`
///
/// Default: tab-separated lines: project_name \t service_name \t status \t kind \t ports
/// --json: array of objects
pub fn cli_services(project_filter: Option<&str>, json_mode: bool) -> i32 {
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let projects = match project_filter {
        Some(filter) => {
            let matched: Vec<_> = state
                .projects
                .iter()
                .filter(|p| p.id == filter || p.name.eq_ignore_ascii_case(filter))
                .collect();
            if matched.is_empty() {
                eprintln!("Project not found: {filter}");
                eprintln!(
                    "Available: {}",
                    state
                        .projects
                        .iter()
                        .map(|p| p.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                return 1;
            }
            matched
        }
        None => state.projects.iter().collect(),
    };

    if json_mode {
        let mut entries = Vec::new();
        for project in &projects {
            for svc in &project.services {
                entries.push(serde_json::json!({
                    "project": project.name,
                    "project_id": project.id,
                    "name": svc.name,
                    "status": svc.status,
                    "kind": svc.kind,
                    "ports": svc.ports,
                    "exit_code": svc.exit_code,
                }));
            }
        }
        #[allow(
            clippy::unwrap_used,
            reason = "entries is a Vec of serde_json::Value — serialization is infallible"
        )]
        let out = serde_json::to_string_pretty(&entries).unwrap();
        println!("{}", out);
    } else {
        for project in &projects {
            for svc in &project.services {
                let ports = svc
                    .ports
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                // project \t name \t status \t kind \t ports
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    project.name, svc.name, svc.status, svc.kind, ports
                );
            }
        }
    }

    0
}

/// `okena service <start|stop|restart> <name> [project] [--json]`
///
/// Sends the action and waits for the service to reach the target status.
/// For start/restart, also waits for port detection to stabilize.
///
/// Default output: name \t status \t ports
/// --json: object with name, status, kind, ports
pub fn cli_service(
    verb: &str,
    service_name: &str,
    project_filter: Option<&str>,
    json_mode: bool,
) -> i32 {
    let (action, target_statuses): (&str, &[&str]) = match verb {
        "start" => ("start_service", &["running"]),
        "stop" => ("stop_service", &["stopped"]),
        "restart" => ("restart_service", &["running"]),
        _ => {
            eprintln!("Unknown service action: {verb}");
            eprintln!("Use: start, stop, restart");
            return 1;
        }
    };

    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let project_id = match resolve_project_id_in_state(&state, project_filter) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    // Fail fast on an unknown service name instead of POSTing the action and
    // polling for up to 30s on a status that will never appear.
    if let Some(project) = state.projects.iter().find(|p| p.id == project_id)
        && !project.services.iter().any(|s| s.name == service_name)
    {
        eprintln!(
            "No service named '{service_name}' in project '{}'.",
            project.name
        );
        let available: Vec<&str> = project.services.iter().map(|s| s.name.as_str()).collect();
        if available.is_empty() {
            eprintln!("That project has no services.");
        } else {
            eprintln!("Available: {}", available.join(", "));
        }
        return 1;
    }

    // Send the action
    let body = serde_json::json!({
        "action": action,
        "project_id": project_id,
        "service_name": service_name,
    });

    if let Err(e) = api_action(&token, &body.to_string()) {
        eprintln!("{e}");
        return 1;
    }

    // Poll until target status is reached
    let wait_for_ports = target_statuses.contains(&"running");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut reached_target = false;
    let mut last_ports: Vec<u16> = Vec::new();
    let mut ports_stable_count = 0u32;

    loop {
        if std::time::Instant::now() > deadline {
            eprintln!("Timeout waiting for service to reach target status.");
            return 1;
        }

        std::thread::sleep(std::time::Duration::from_secs(1));

        let state = match fetch_state(&token) {
            Ok(s) => s,
            Err(_) => continue,
        };

        let svc = state
            .projects
            .iter()
            .find(|p| p.id == project_id)
            .and_then(|p| p.services.iter().find(|s| s.name == service_name));

        let Some(svc) = svc else { continue };

        // Check for failure
        if svc.status == "crashed" {
            let exit_info = svc
                .exit_code
                .map(|c| format!(" (exit code {})", c))
                .unwrap_or_default();
            eprintln!("Service crashed{exit_info}.");
            return 1;
        }

        if target_statuses.contains(&svc.status.as_str()) {
            reached_target = true;

            if !wait_for_ports {
                // For stop: done immediately
                print_service_result(svc, json_mode);
                return 0;
            }

            // For start/restart: wait for ports to stabilize
            if svc.ports == last_ports {
                ports_stable_count += 1;
            } else {
                last_ports = svc.ports.clone();
                ports_stable_count = 0;
            }

            // Ports stable for 2 consecutive checks, or 5s after running with no ports
            if ports_stable_count >= 2 {
                print_service_result(svc, json_mode);
                return 0;
            }
        } else if reached_target {
            // Was running but status changed (e.g. crashed after start)
            eprintln!("Service status changed unexpectedly to '{}'.", svc.status);
            return 1;
        }
    }
}

fn print_service_result(svc: &okena_core::api::ApiServiceInfo, json_mode: bool) {
    if json_mode {
        println!(
            "{}",
            serde_json::json!({
                "name": svc.name,
                "status": svc.status,
                "kind": svc.kind,
                "ports": svc.ports,
                "exit_code": svc.exit_code,
            })
        );
    } else {
        let ports = svc
            .ports
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(",");
        println!("{}\t{}\t{}", svc.name, svc.status, ports);
    }
}

/// `okena whoami [--json]`
///
/// Default: tab-separated: terminal_id \t project_id \t project_name \t project_path
/// --json: object
pub fn cli_whoami(json_mode: bool) -> i32 {
    let terminal_id = match std::env::var("OKENA_TERMINAL_ID") {
        Ok(id) => id,
        Err(_) => {
            let msg = "Not running inside an Okena terminal (OKENA_TERMINAL_ID not set).";
            if json_mode {
                eprintln!("{}", serde_json::json!({ "error": msg }));
            } else {
                eprintln!("{msg}");
            }
            return 1;
        }
    };

    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            if json_mode {
                println!("{}", serde_json::json!({ "terminal_id": terminal_id }));
            } else {
                println!("{terminal_id}");
            }
            eprintln!("Warning: could not reach Okena server: {e}");
            return 0;
        }
    };

    match fetch_state(&token) {
        Ok(state) => {
            if let Some(project) = resolve::project_of_terminal(&state, &terminal_id) {
                if json_mode {
                    println!(
                        "{}",
                        serde_json::json!({
                            "terminal_id": terminal_id,
                            "project_id": project.id,
                            "project_name": project.name,
                            "project_path": project.path,
                        })
                    );
                } else {
                    println!(
                        "{}\t{}\t{}\t{}",
                        terminal_id, project.id, project.name, project.path
                    );
                }
                return 0;
            }

            // Terminal not found in any project
            if json_mode {
                println!("{}", serde_json::json!({ "terminal_id": terminal_id }));
            } else {
                println!("{terminal_id}");
            }
            0
        }
        Err(e) => {
            if json_mode {
                println!("{}", serde_json::json!({ "terminal_id": terminal_id }));
            } else {
                println!("{terminal_id}");
            }
            eprintln!("Warning: could not fetch state: {e}");
            0
        }
    }
}

pub(crate) fn fetch_state(token: &str) -> Result<StateResponse, String> {
    let body = api_get("/v1/state", token)?;
    serde_json::from_str(&body).map_err(|e| format!("Failed to parse state: {e}"))
}

/// Resolve a project ID from a name/id filter, or pick the only project if
/// unambiguous. Operates over an already-fetched state (no I/O) so callers that
/// need the state for follow-up validation don't fetch it twice.
fn resolve_project_id_in_state(
    state: &StateResponse,
    filter: Option<&str>,
) -> Result<String, String> {
    match filter {
        Some(f) => {
            for p in &state.projects {
                if p.id == f || p.name.eq_ignore_ascii_case(f) {
                    return Ok(p.id.clone());
                }
            }
            Err(format!(
                "Project not found: {f}\nAvailable: {}",
                state
                    .projects
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
        None => {
            if state.projects.len() == 1 {
                Ok(state.projects[0].id.clone())
            } else if let Some(id) = &state.focused_project_id {
                Ok(id.clone())
            } else {
                Err(format!(
                    "Multiple projects — specify which one: {}",
                    state
                        .projects
                        .iter()
                        .map(|p| p.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            }
        }
    }
}

// ── Shared helpers for the new command surface ───────────────────────────────

/// Fetch state and run a closure that builds an action JSON body, then POST it.
/// `build` receives the parsed state so it can resolve filters → ids/paths.
/// Returns the (possibly empty) response body on success.
pub(crate) fn with_state_post<F>(build: F) -> i32
where
    F: FnOnce(&StateResponse) -> Result<serde_json::Value, String>,
{
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let body = match build(&state) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    post_action(&token, &body)
}

/// POST an action body and print any non-empty response on stdout.
pub(crate) fn post_action(token: &str, body: &serde_json::Value) -> i32 {
    match api_action(token, &body.to_string()) {
        Ok(resp) => {
            if !resp.trim().is_empty() {
                println!("{}", resp.trim());
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            action_error_exit_code(&e)
        }
    }
}

/// 1, or `EXIT_RETRYABLE` when the daemon could not confirm a terminal's
/// processes stopped (`TEARDOWN_UNVERIFIED`): a retry a few seconds later
/// usually succeeds.
fn action_error_exit_code(error: &str) -> i32 {
    if error.contains(okena_core::api::TEARDOWN_UNVERIFIED) {
        okena_core::api::EXIT_RETRYABLE
    } else {
        1
    }
}

/// POST an action and parse the JSON response, printing selected id field(s).
/// `id_fields` are response keys to print (each on its own line) — used for
/// commands that return new ids (e.g. `project_id`, `terminal_ids`).
fn post_action_print_ids(token: &str, body: &serde_json::Value, id_fields: &[&str]) -> i32 {
    match api_action(token, &body.to_string()) {
        Ok(resp) => {
            print_response_ids(&resp, id_fields);
            0
        }
        Err(e) => {
            eprintln!("{e}");
            action_error_exit_code(&e)
        }
    }
}

/// Print the requested id field(s) from an action response body. Handles both
/// scalar string fields and arrays of strings (e.g. `terminal_ids`).
fn print_response_ids(resp: &str, id_fields: &[&str]) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(resp) else {
        // No JSON body — print raw if any.
        if !resp.trim().is_empty() {
            println!("{}", resp.trim());
        }
        return;
    };
    for field in id_fields {
        match v.get(field) {
            Some(serde_json::Value::String(s)) => println!("{s}"),
            Some(serde_json::Value::Array(arr)) => {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        println!("{s}");
                    }
                }
            }
            _ => {}
        }
    }
}

/// Resolve a folder by exact id or case-insensitive name.
fn resolve_folder_id(state: &StateResponse, filter: &str) -> Result<String, String> {
    if let Some(f) = state.folders.iter().find(|f| f.id == filter) {
        return Ok(f.id.clone());
    }
    if let Some(f) = state
        .folders
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(filter))
    {
        return Ok(f.id.clone());
    }
    let available = if state.folders.is_empty() {
        "(none)".to_string()
    } else {
        state
            .folders
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(format!("Folder not found: {filter}\nFolders: {available}"))
}

/// Validate a color against FolderColor's serde names (all lowercase).
pub(crate) fn validate_color(color: &str) -> Result<String, String> {
    const COLORS: &[&str] = &[
        "default", "red", "orange", "yellow", "lime", "green", "teal", "cyan", "blue", "indigo",
        "purple", "pink",
    ];
    let lc = color.to_ascii_lowercase();
    if COLORS.contains(&lc.as_str()) {
        Ok(lc)
    } else {
        Err(format!(
            "Invalid color: {color}\nValid colors: {}",
            COLORS.join(", ")
        ))
    }
}

/// Map a user key string to a serialized `SpecialKey` (the JSON the action body
/// carries). Named keys serialize to a bare string (e.g. `"Enter"`); a generic
/// `ctrl-<letter>` chord serializes to `{"Ctrl":"l"}`. Supports the canonical
/// names plus friendly aliases.
fn map_special_key(key: &str) -> Result<serde_json::Value, String> {
    let k = key.to_ascii_lowercase().replace(['-', '_', ' '], "");
    let named = match k.as_str() {
        "enter" | "return" | "cr" => Some("Enter"),
        "escape" | "esc" => Some("Escape"),
        "ctrlc" => Some("CtrlC"),
        "ctrld" => Some("CtrlD"),
        "ctrlz" => Some("CtrlZ"),
        "tab" => Some("Tab"),
        "arrowup" | "up" => Some("ArrowUp"),
        "arrowdown" | "down" => Some("ArrowDown"),
        "arrowleft" | "left" => Some("ArrowLeft"),
        "arrowright" | "right" => Some("ArrowRight"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" | "pgup" => Some("PageUp"),
        "pagedown" | "pgdn" => Some("PageDown"),
        "backspace" | "bs" => Some("Backspace"),
        "delete" | "del" => Some("Delete"),
        _ => None,
    };
    if let Some(name) = named {
        return Ok(serde_json::Value::String(name.to_string()));
    }

    // Generic ctrl-<letter> chord (e.g. ctrl-l, ctrl-a, ctrl-u). Separators were
    // already stripped above, so "ctrl-l" arrives here as "ctrll".
    if let Some(rest) = k.strip_prefix("ctrl")
        && rest.chars().count() == 1
        && let Some(c) = rest.chars().next()
        && c.is_ascii_alphabetic()
    {
        return Ok(serde_json::json!({ "Ctrl": c }));
    }

    Err(format!(
        "Unknown key: {key}\nValid keys: enter, esc, tab, up, down, left, right, home, end, pageup, pagedown, backspace, delete, ctrl-<a-z> (e.g. ctrl-c, ctrl-l, ctrl-u)"
    ))
}

/// Parse a split/direction argument ("h"/"v" or full names).
fn parse_direction(dir: &str) -> Result<&'static str, String> {
    match dir.to_ascii_lowercase().as_str() {
        "h" | "horizontal" => Ok("horizontal"),
        "v" | "vertical" => Ok("vertical"),
        _ => Err(format!("Invalid direction: {dir} (use h or v)")),
    }
}

// ── Orientation ──────────────────────────────────────────────────────────────

/// `okena ls [--json]`
pub fn cli_ls(json_mode: bool) -> i32 {
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if json_mode {
        // Structured form of the text overview: windows with their visible
        // projects (ids resolved to names) + focus, and per-project the
        // overview-relevant fields (hidden, git, terminals, layout tree).
        // (For the full raw dump use `okena state`.)
        let name_for = |pid: &str| {
            state
                .projects
                .iter()
                .find(|p| p.id == pid)
                .map(|p| p.name.clone())
        };
        let windows: Vec<serde_json::Value> = state
            .windows
            .iter()
            .map(|w| {
                let visible: Vec<serde_json::Value> = w
                    .visible_project_ids
                    .iter()
                    .map(|pid| serde_json::json!({ "id": pid, "name": name_for(pid) }))
                    .collect();
                serde_json::json!({
                    "id": w.id,
                    "kind": w.kind,
                    "active": w.active,
                    "focused_project_id": w.focused_project_id,
                    "focused_terminal_id": w.focused_terminal_id,
                    "fullscreen": w.fullscreen,
                    "visible_projects": visible,
                })
            })
            .collect();
        let projects: Vec<serde_json::Value> = state
            .projects
            .iter()
            .map(|p| {
                let terminals: Vec<String> = resolve::project_terminals(p)
                    .iter()
                    .map(|t| t.terminal_id.clone())
                    .collect();
                serde_json::json!({
                    "id": p.id,
                    "name": p.name,
                    "path": p.path,
                    "hidden": !p.show_in_overview,
                    "status": p.status,
                    "git": p.git_status,
                    "terminals": terminals,
                    "layout": p.layout,
                })
            })
            .collect();
        let out = serde_json::json!({ "windows": windows, "projects": projects });
        match serde_json::to_string_pretty(&out) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("Failed to serialize: {e}");
                return 1;
            }
        }
        return 0;
    }
    let board = state
        .projects
        .iter()
        .any(|p| p.status.is_some())
        .then(|| crate::status::try_fetch_board(&token))
        .flatten();
    render_ls(&state, board.as_ref());
    0
}

/// Resolve a project id to its display name, falling back to the id.
fn project_name_for(state: &StateResponse, id: &str) -> String {
    state
        .projects
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.name.clone())
        .unwrap_or_else(|| id.to_string())
}

/// Resolve a project id + terminal id to "<proj>/<term-name>".
fn term_label(state: &StateResponse, project_id: &str, terminal_id: &str) -> String {
    let proj = state.projects.iter().find(|p| p.id == project_id);
    let pname = proj.map(|p| p.name.as_str()).unwrap_or(project_id);
    let tname = proj
        .and_then(|p| p.terminal_names.get(terminal_id))
        .map(|s| s.as_str())
        .unwrap_or(terminal_id);
    format!("{pname}/{tname}")
}

/// Shorten a window id for display: "main" stays, UUIDs are truncated to 8.
fn short_window_id(id: &str) -> String {
    if id == "main" {
        id.to_string()
    } else {
        id.chars().take(8).collect()
    }
}

/// Render the human-readable `ls` overview (windows + projects + layout tree).
fn render_ls(
    state: &StateResponse,
    board: Option<&okena_workspace::settings::StatusBoardSettings>,
) {
    if !state.windows.is_empty() {
        println!("WINDOWS");
        for w in &state.windows {
            let marker = if w.active { "*" } else { "" };
            let id = short_window_id(&w.id);
            let mut parts: Vec<String> = Vec::new();
            if let (Some(pid), Some(tid)) = (&w.focused_project_id, &w.focused_terminal_id) {
                parts.push(format!("focus {}", term_label(state, pid, tid)));
            } else if let Some(pid) = &w.focused_project_id {
                parts.push(format!("focus {}", project_name_for(state, pid)));
            }
            if !w.visible_project_ids.is_empty() {
                let names: Vec<String> = w
                    .visible_project_ids
                    .iter()
                    .map(|pid| project_name_for(state, pid))
                    .collect();
                parts.push(format!("visible: {}", names.join(", ")));
            }
            if let Some(fs) = &w.fullscreen {
                parts.push(format!(
                    "[fullscreen {}]",
                    term_label(state, &fs.project_id, &fs.terminal_id)
                ));
            }
            println!("  {id}{marker}\t{}", parts.join("   "));
        }
    }

    println!("PROJECTS");
    for p in &state.projects {
        let mut header = format!("  {}\t{}", p.name, p.path);
        if let Some(git) = &p.git_status
            && let Some(branch) = &git.branch
        {
            header.push_str(&format!(
                "\t[{} +{} -{}]",
                branch, git.lines_added, git.lines_removed
            ));
        }
        if let Some(status) = &p.status {
            header.push_str(&format!(
                "\tstatus: {}",
                crate::status::status_label(status, board)
            ));
        }
        if !p.show_in_overview {
            header.push_str(" (hidden)");
        }
        println!("{header}");
        if let Some(layout) = &p.layout {
            render_layout(layout, p, 2);
        }
    }
}

/// Recursively render a project's layout tree with indentation.
fn render_layout(node: &okena_core::api::ApiLayoutNode, project: &ApiProject, depth: usize) {
    use okena_core::api::ApiLayoutNode;
    let indent = "  ".repeat(depth);
    match node {
        ApiLayoutNode::Terminal {
            terminal_id,
            minimized,
            detached,
            ..
        } => {
            let id = terminal_id.as_deref().unwrap_or("(empty)");
            let short = if id.len() > 8 { &id[..8] } else { id };
            let name = terminal_id
                .as_ref()
                .and_then(|tid| project.terminal_names.get(tid))
                .map(|s| s.as_str())
                .unwrap_or("");
            let mut flags = Vec::new();
            if *minimized {
                flags.push("minimized");
            }
            if *detached {
                flags.push("detached");
            }
            let flag_str = if flags.is_empty() {
                String::new()
            } else {
                format!(" ({})", flags.join(", "))
            };
            println!("{indent}term {short} {name}{flag_str}");
        }
        ApiLayoutNode::Split {
            direction,
            children,
            ..
        } => {
            let d = match direction {
                okena_core::types::SplitDirection::Horizontal => "h",
                okena_core::types::SplitDirection::Vertical => "v",
            };
            println!("{indent}split({d})");
            for child in children {
                render_layout(child, project, depth + 1);
            }
        }
        ApiLayoutNode::Tabs {
            children,
            active_tab,
        } => {
            println!("{indent}tabs");
            for (i, child) in children.iter().enumerate() {
                let active = if i == *active_tab { "*" } else { " " };
                print!("{}{active}", "  ".repeat(depth + 1));
                // Render the tab child inline (its own indent absorbed by prefix).
                render_layout_inline(child, project, depth + 1);
            }
        }
    }
}

/// Render a tabs child after the active-marker prefix has been printed.
fn render_layout_inline(node: &okena_core::api::ApiLayoutNode, project: &ApiProject, depth: usize) {
    use okena_core::api::ApiLayoutNode;
    match node {
        ApiLayoutNode::Terminal { .. } => {
            // Re-render the terminal line without its leading indent.
            let mut buf = Vec::new();
            render_terminal_line(node, project, &mut buf);
            println!("{}", String::from_utf8_lossy(&buf).trim_start());
        }
        _ => {
            println!();
            render_layout(node, project, depth + 1);
        }
    }
}

/// Helper: format a Terminal node line into a buffer (used by inline tab render).
fn render_terminal_line(
    node: &okena_core::api::ApiLayoutNode,
    project: &ApiProject,
    buf: &mut Vec<u8>,
) {
    use okena_core::api::ApiLayoutNode;
    use std::io::Write as _;
    if let ApiLayoutNode::Terminal {
        terminal_id,
        minimized,
        detached,
        ..
    } = node
    {
        let id = terminal_id.as_deref().unwrap_or("(empty)");
        let short = if id.len() > 8 { &id[..8] } else { id };
        let name = terminal_id
            .as_ref()
            .and_then(|tid| project.terminal_names.get(tid))
            .map(|s| s.as_str())
            .unwrap_or("");
        let mut flags = Vec::new();
        if *minimized {
            flags.push("minimized");
        }
        if *detached {
            flags.push("detached");
        }
        let flag_str = if flags.is_empty() {
            String::new()
        } else {
            format!(" ({})", flags.join(", "))
        };
        let _ = write!(buf, "term {short} {name}{flag_str}");
    }
}

/// `okena term ls [project] [--json]`
pub fn cli_term_ls(project_filter: Option<&str>, json_mode: bool) -> i32 {
    with_state_read(|state| {
        let projects: Vec<&ApiProject> = match project_filter {
            Some(f) => vec![resolve::resolve_project(state, f)?],
            None => state.projects.iter().collect(),
        };
        if json_mode {
            let mut entries = Vec::new();
            for p in &projects {
                for t in resolve::project_terminals(p) {
                    entries.push(serde_json::json!({
                        "terminal_id": t.terminal_id,
                        "name": t.name,
                        "project_id": p.id,
                        "project_name": p.name,
                    }));
                }
            }
            #[allow(
                clippy::unwrap_used,
                reason = "entries is a Vec of serde_json::Value — serialization is infallible"
            )]
            let out = serde_json::to_string_pretty(&entries).unwrap();
            println!("{out}");
        } else {
            for p in &projects {
                for t in resolve::project_terminals(p) {
                    // terminal_id \t name \t project_name
                    println!("{}\t{}\t{}", t.terminal_id, t.name, p.name);
                }
            }
        }
        Ok(())
    })
}

/// Fetch state and run a read-only closure (for listing commands).
fn with_state_read<F>(f: F) -> i32
where
    F: FnOnce(&StateResponse) -> Result<(), String>,
{
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match f(&state) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

// ── Projects ─────────────────────────────────────────────────────────────────

/// `okena project add <path> [--name <n>] [--hidden] [--folder <f>]`
pub fn cli_project_add(
    path: &str,
    name: Option<&str>,
    hidden: bool,
    folder: Option<&str>,
    top_level: bool,
    window: Option<&str>,
) -> i32 {
    // Canonicalize the path to an absolute path (resolve relative to CWD).
    let abs = match std::fs::canonicalize(path) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Cannot resolve path '{path}': {e}");
            return 1;
        }
    };
    let abs_str = abs.to_string_lossy().into_owned();
    let project_name = name.map(|s| s.to_string()).unwrap_or_else(|| {
        abs.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| abs_str.clone())
    });

    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let mut body = serde_json::json!({
        "action": "add_project",
        "name": project_name,
        "path": abs_str,
    });
    // A worktree row cannot live in a folder, so `--folder` keeps it top-level.
    // Sent only when on: a daemon older than the field refuses unknown fields,
    // and `--top-level` must keep working against it.
    if !top_level && folder.is_none() {
        body["nest_worktree"] = serde_json::Value::Bool(true);
    }
    let resp = match api_action(&token, &body.to_string()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap_or(serde_json::Value::Null);
    let project_id = match v.get("project_id").and_then(|x| x.as_str()) {
        Some(id) => id.to_string(),
        None => {
            eprintln!("add_project did not return a project_id.\n{resp}");
            return 1;
        }
    };
    println!("{project_id}");
    if let Some(parent_id) = v.get("parent_project_id").and_then(|x| x.as_str()) {
        let parent = fetch_state(&token)
            .ok()
            .and_then(|state| {
                state
                    .projects
                    .iter()
                    .find(|p| p.id == parent_id)
                    .map(|p| p.name.clone())
            })
            .unwrap_or_else(|| parent_id.to_string());
        eprintln!(
            "Added as a worktree of '{parent}'. Pass --top-level to add a linked worktree as its own project."
        );
        // The daemon labels a nested worktree by its branch; an explicit name wins.
        if let Some(name) = name {
            let rename = serde_json::json!({
                "action": "rename_project",
                "project_id": project_id,
                "name": name,
            });
            if let Err(e) = api_action(&token, &rename.to_string()) {
                eprintln!("Warning: failed to name the worktree: {e}");
                return 1;
            }
        }
    } else if let Some(reason) = v.get("not_nested").and_then(|x| x.as_str()) {
        eprintln!("Added as a top-level project: {reason}.");
    }
    project_add_followups(&token, &project_id, hidden, folder, window)
}

/// `okena project clone <url> [--into <dir>] [--dir <n>] [--name <n>] [--hidden] [--folder <f>]`
///
/// Clones into `<into>/<dir>`, where `--into` defaults to the CWD and `--dir`
/// to the name `git clone` would pick. The clone runs in the background on the
/// daemon (see the `pending` note below), so this returns as soon as the
/// project row exists.
pub fn cli_project_clone(
    url: &str,
    into: Option<&str>,
    dir: Option<&str>,
    name: Option<&str>,
    hidden: bool,
    folder: Option<&str>,
    window: Option<&str>,
) -> i32 {
    let directory = match dir
        .map(|d| d.to_string())
        .or_else(|| okena_git::clone_dir_name(url))
    {
        Some(d) => d,
        None => {
            eprintln!(
                "Cannot derive a directory name from '{url}' — pass --dir <name> to set one."
            );
            return 1;
        }
    };
    // Resolve `--into` against the CWD so a relative parent means the same
    // thing it would to `git clone`. The daemon is normally the same host, but
    // it does not share this process's working directory.
    let parent = into.map(std::path::PathBuf::from).unwrap_or_default();
    let parent = match std::path::absolute(if parent.as_os_str().is_empty() {
        std::path::Path::new(".")
    } else {
        parent.as_path()
    }) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            eprintln!("Cannot resolve target directory: {e}");
            return 1;
        }
    };

    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let body = serde_json::json!({
        "action": "clone_project",
        "url": url,
        "parent_dir": parent,
        "directory": directory,
        "name": name.unwrap_or(&directory),
    });
    let resp = match api_action(&token, &body.to_string()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap_or(serde_json::Value::Null);
    let project_id = match v.get("project_id").and_then(|x| x.as_str()) {
        Some(id) => id.to_string(),
        None => {
            eprintln!("clone_project did not return a project_id.\n{resp}");
            return 1;
        }
    };
    print_response_ids(&resp, &["project_id", "path"]);
    // The clone is OPTIMISTIC, same contract as `worktree add`: `pending: true`
    // means the checkout is still running, so `path` does not exist on disk yet.
    // On a later failure the row is removed from state (visible in `okena ls`)
    // plus a toast.
    if v.get("pending").and_then(|p| p.as_bool()).unwrap_or(false) {
        eprintln!("clone started in the background; the path will exist once it completes");
    }
    project_add_followups(&token, &project_id, hidden, folder, window)
}

/// Post-add placement shared by `project add` and `project clone`: hide the
/// project and/or move it into a folder. Returns the process exit code.
fn project_add_followups(
    token: &str,
    project_id: &str,
    hidden: bool,
    folder: Option<&str>,
    window: Option<&str>,
) -> i32 {
    // Follow-up: hide.
    if hidden {
        let mut hide_body = serde_json::json!({
            "action": "set_project_show_in_overview",
            "project_id": project_id,
            "show": false,
        });
        if let Some(w) = window
            && let Err(e) = apply_window(&mut hide_body, token, w)
        {
            eprintln!("{e}");
            return 1;
        }
        if let Err(e) = api_action(token, &hide_body.to_string()) {
            eprintln!("Warning: failed to hide project: {e}");
            return 1;
        }
    }

    // Follow-up: move into a folder.
    if let Some(folder_filter) = folder {
        let state = match fetch_state(token) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Warning: could not resolve folder: {e}");
                return 1;
            }
        };
        let folder_id = match resolve_folder_id(&state, folder_filter) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        let move_body = serde_json::json!({
            "action": "move_project_to_folder",
            "project_id": project_id,
            "folder_id": folder_id,
        });
        if let Err(e) = api_action(token, &move_body.to_string()) {
            eprintln!("Warning: failed to move project into folder: {e}");
            return 1;
        }
    }

    0
}

/// Resolve a `--window` filter against state and inject it into `body`.
/// Returns `Err` with a message on failure so the caller can abort instead of
/// silently landing the action on the focused window.
fn apply_window(body: &mut serde_json::Value, token: &str, window: &str) -> Result<(), String> {
    let win = fetch_state(token).and_then(|s| resolve::resolve_window(&s, window))?;
    body["window"] = serde_json::Value::String(win);
    Ok(())
}

/// `okena project rm <project>` — unlinks the project from Okena (the folder on
/// disk is untouched; for worktrees use `okena worktree rm` to remove the checkout).
pub fn cli_project_rm(project: &str) -> i32 {
    with_state_post(|state| {
        let p = resolve::resolve_project(state, project)?;
        if p.worktree_info.is_some() {
            eprintln!(
                "Hint: '{}' is a worktree project — consider `okena worktree rm` instead.",
                p.name
            );
        }
        Ok(serde_json::json!({
            "action": "delete_project",
            "project_id": p.id,
        }))
    })
}

/// `okena project show|hide <project> [--window]`
pub fn cli_project_show(project: &str, show: bool, window: Option<&str>) -> i32 {
    with_state_post(|state| {
        let p = resolve::resolve_project(state, project)?;
        let mut body = serde_json::json!({
            "action": "set_project_show_in_overview",
            "project_id": p.id,
            "show": show,
        });
        if let Some(w) = window {
            body["window"] = serde_json::Value::String(resolve::resolve_window(state, w)?);
        }
        Ok(body)
    })
}

/// `okena project rename <project> <name>`
pub fn cli_project_rename(project: &str, name: &str) -> i32 {
    with_state_post(|state| {
        let p = resolve::resolve_project(state, project)?;
        Ok(serde_json::json!({
            "action": "rename_project",
            "project_id": p.id,
            "name": name,
        }))
    })
}

/// `okena project space <project> <space>`
pub fn cli_project_space(project: &str, space: &str) -> i32 {
    with_state_post(|state| {
        let p = resolve::resolve_project(state, project)?;
        Ok(serde_json::json!({
            "action": "agent_move_to_space",
            "project_id": p.id,
            "space": space,
        }))
    })
}

/// `okena project color <project> <color>`
pub fn cli_project_color(project: &str, color: &str) -> i32 {
    let color = match validate_color(color) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    with_state_post(|state| {
        let p = resolve::resolve_project(state, project)?;
        Ok(serde_json::json!({
            "action": "set_project_color",
            "project_id": p.id,
            "color": color,
        }))
    })
}

/// `okena project set-parent <project> (<parent> | --top-level)`
pub fn cli_project_set_parent(project: &str, parent: Option<&str>) -> i32 {
    with_state_post(|state| {
        let p = resolve::resolve_project(state, project)?;
        let parent_id = parent
            .map(|parent| resolve::resolve_project(state, parent).map(|p| p.id.clone()))
            .transpose()?;
        Ok(serde_json::json!({
            "action": "set_project_parent",
            "project_id": p.id,
            "parent_project_id": parent_id,
        }))
    })
}

/// `okena project focus <project> [--window]`
pub fn cli_project_focus(project: &str, window: Option<&str>) -> i32 {
    with_state_post(|state| {
        let p = resolve::resolve_project(state, project)?;
        let terminal_id = resolve::first_terminal_id(p)
            .ok_or_else(|| format!("Project '{}' has no terminal to focus.", p.name))?;
        let mut body = serde_json::json!({
            "action": "focus_terminal",
            "project_id": p.id,
            "terminal_id": terminal_id,
        });
        if let Some(w) = window {
            body["window"] = serde_json::Value::String(resolve::resolve_window(state, w)?);
        }
        Ok(body)
    })
}

// ── Worktrees ────────────────────────────────────────────────────────────────

/// `worktree add` flags beyond the branch and window.
pub struct WorktreeAddOptions {
    pub wait: bool,
    pub layout: Option<okena_core::api::WorktreeLayout>,
    pub terminal_name: Option<String>,
}

/// `okena worktree add <project> <branch> [--new-branch] [--wait] [--layout l] [--name n]`
pub fn cli_worktree_add(
    project: &str,
    branch: &str,
    new_branch: bool,
    window: Option<&str>,
    options: WorktreeAddOptions,
) -> i32 {
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let p = match resolve::resolve_project(&state, project) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mut body = serde_json::json!({
        "action": "create_worktree",
        "project_id": p.id,
        "branch": branch,
        "create_branch": new_branch,
        "layout": options.layout,
        "terminal_name": options.terminal_name,
        "wait": options.wait,
    });
    if let Some(w) = window {
        match resolve::resolve_window(&state, w) {
            Ok(win) => body["window"] = serde_json::Value::String(win),
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    }
    match api_action(&token, &body.to_string()) {
        Ok(resp) => {
            // Returns {project_id, path, pending} — print project_id and path to
            // stdout (scripting). The create is OPTIMISTIC: `pending: true` means
            // the checkout is still running in the background, so `path` does not
            // exist on disk yet — warn on stderr so a script does not `cd` into it
            // immediately. On a later background failure the row is removed from
            // state (observable via `okena ls` / `okena state`) plus a toast.
            // `--wait` gets the ready worktree with its first terminal instead.
            print_response_ids(&resp, &["project_id", "path", "terminal_id"]);
            let pending = serde_json::from_str::<serde_json::Value>(&resp)
                .ok()
                .and_then(|v| v.get("pending").and_then(|p| p.as_bool()))
                .unwrap_or(false);
            if pending {
                eprintln!(
                    "worktree creation started in the background; the path will exist once the checkout completes"
                );
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// `okena worktree rm <worktree> [--force]`
pub fn cli_worktree_rm(worktree: &str, force: bool) -> i32 {
    with_state_post(|state| {
        let p = resolve::resolve_project(state, worktree)?;
        Ok(serde_json::json!({
            "action": "remove_worktree_project",
            "project_id": p.id,
            "force": force,
        }))
    })
}

// ── Folders ──────────────────────────────────────────────────────────────────

/// `okena folder add <name>`
pub fn cli_folder_add(name: &str) -> i32 {
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let body = serde_json::json!({ "action": "create_folder", "name": name });
    post_action_print_ids(&token, &body, &["folder_id"])
}

/// `okena folder rm <folder>`
pub fn cli_folder_rm(folder: &str) -> i32 {
    with_state_post(|state| {
        let folder_id = resolve_folder_id(state, folder)?;
        Ok(serde_json::json!({ "action": "delete_folder", "folder_id": folder_id }))
    })
}

/// `okena folder rename <folder> <name>`
pub fn cli_folder_rename(folder: &str, name: &str) -> i32 {
    with_state_post(|state| {
        let folder_id = resolve_folder_id(state, folder)?;
        Ok(serde_json::json!({
            "action": "rename_folder",
            "folder_id": folder_id,
            "name": name,
        }))
    })
}

// ── Terminals & layout ───────────────────────────────────────────────────────

/// `okena term new <project>`
pub fn cli_term_new(project: &str) -> i32 {
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let p = match resolve::resolve_project(&state, project) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let body = serde_json::json!({ "action": "create_terminal", "project_id": p.id });
    post_action_print_ids(&token, &body, &["terminal_ids"])
}

/// `okena term close <terminal>`
pub fn cli_term_close(terminal: &str) -> i32 {
    with_state_post(|state| {
        let (project_id, terminal_id) = resolve::resolve_terminal(state, terminal)?;
        Ok(serde_json::json!({
            "action": "close_terminal",
            "project_id": project_id,
            "terminal_id": terminal_id,
        }))
    })
}

/// `okena term focus <terminal> [--window]`
pub fn cli_term_focus(terminal: &str, window: Option<&str>) -> i32 {
    with_state_post(|state| {
        let (project_id, terminal_id) = resolve::resolve_terminal(state, terminal)?;
        let mut body = serde_json::json!({
            "action": "focus_terminal",
            "project_id": project_id,
            "terminal_id": terminal_id,
        });
        if let Some(w) = window {
            body["window"] = serde_json::Value::String(resolve::resolve_window(state, w)?);
        }
        Ok(body)
    })
}

/// `okena term rename <terminal> <name>`
pub fn cli_term_rename(terminal: &str, name: &str) -> i32 {
    with_state_post(|state| {
        let (project_id, terminal_id) = resolve::resolve_terminal(state, terminal)?;
        Ok(serde_json::json!({
            "action": "rename_terminal",
            "project_id": project_id,
            "terminal_id": terminal_id,
            "name": name,
        }))
    })
}

/// `okena term split <terminal> <h|v>`
pub fn cli_term_split(terminal: &str, direction: &str) -> i32 {
    let direction = match parse_direction(direction) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let (project_id, terminal_id) = match resolve::resolve_terminal(&state, terminal) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let p = match state.projects.iter().find(|p| p.id == project_id) {
        Some(p) => p,
        None => {
            eprintln!("Internal error: resolved project {project_id} missing from state");
            return 1;
        }
    };
    let path = match resolve::resolve_terminal_path(p, &terminal_id) {
        Some(path) => path,
        None => {
            eprintln!("Could not resolve layout path for terminal {terminal_id}");
            return 1;
        }
    };
    let body = serde_json::json!({
        "action": "split_terminal",
        "project_id": project_id,
        "path": path,
        "direction": direction,
    });
    post_action_print_ids(&token, &body, &["terminal_ids"])
}

/// `okena term tab <terminal>`
pub fn cli_term_tab(terminal: &str) -> i32 {
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let (project_id, terminal_id) = match resolve::resolve_terminal(&state, terminal) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let p = match state.projects.iter().find(|p| p.id == project_id) {
        Some(p) => p,
        None => {
            eprintln!("Internal error: resolved project {project_id} missing from state");
            return 1;
        }
    };
    let path = match resolve::resolve_terminal_path(p, &terminal_id) {
        Some(path) => path,
        None => {
            eprintln!("Could not resolve layout path for terminal {terminal_id}");
            return 1;
        }
    };
    // `in_group: false` mirrors the UI's add-tab button: if the terminal's
    // parent is already a Tabs container the new tab joins it, otherwise the
    // terminal is wrapped in a fresh Tabs group. `in_group: true` only works
    // when `path` points *at* an existing Tabs node, which we never produce
    // here (we always resolve to a terminal leaf) — so it was a silent no-op.
    let body = serde_json::json!({
        "action": "add_tab",
        "project_id": project_id,
        "path": path,
        "in_group": false,
    });
    post_action_print_ids(&token, &body, &["terminal_ids"])
}

/// `okena term minimize <terminal>`
pub fn cli_term_minimize(terminal: &str) -> i32 {
    with_state_post(|state| {
        let (project_id, terminal_id) = resolve::resolve_terminal(state, terminal)?;
        Ok(serde_json::json!({
            "action": "toggle_minimized",
            "project_id": project_id,
            "terminal_id": terminal_id,
        }))
    })
}

/// `okena term fullscreen <terminal> [--off] [--window]`
pub fn cli_term_fullscreen(terminal: &str, off: bool, window: Option<&str>) -> i32 {
    with_state_post(|state| {
        let (project_id, terminal_id) = resolve::resolve_terminal(state, terminal)?;
        let mut body = serde_json::json!({
            "action": "set_fullscreen",
            "project_id": project_id,
            "terminal_id": if off { serde_json::Value::Null } else { serde_json::Value::String(terminal_id) },
        });
        if let Some(w) = window {
            body["window"] = serde_json::Value::String(resolve::resolve_window(state, w)?);
        }
        Ok(body)
    })
}

// ── Windows ──────────────────────────────────────────────────────────────────

/// `okena window layout <columns|rows|grid> [--min-width N] [--min-height N]`
///
/// The tile sizes are app settings, so they are set first; the mode is
/// per-window presentation the daemon pushes on to the attached desktops.
pub fn cli_window_layout(
    mode: okena_core::types::ProjectLayoutMode,
    min_width: Option<f32>,
    min_height: Option<f32>,
    window: Option<&str>,
) -> i32 {
    let mut patch = serde_json::Map::new();
    if let Some(width) = min_width {
        patch.insert("min_tile_width".into(), width.into());
    }
    if let Some(height) = min_height {
        patch.insert("min_tile_height".into(), height.into());
    }
    if !patch.is_empty() {
        let body = serde_json::json!({ "action": "set_settings", "patch": patch });
        if let Err(e) = post_action_body(&body) {
            eprintln!("{e}");
            return 1;
        }
    }
    with_state_post(|state| {
        let window = window
            .map(|w| resolve::resolve_window(state, w))
            .transpose()?;
        serde_json::to_value(okena_core::api::ActionRequest::SetProjectLayout { mode, window })
            .map_err(|e| e.to_string())
    })
}

// ── I/O (the agent loop) ─────────────────────────────────────────────────────

/// `okena send <terminal> <text...>`
pub fn cli_send(terminal: &str, text: &[String]) -> i32 {
    let text = text.join(" ");
    with_state_post(|state| {
        let terminal_id = resolve::resolve_terminal_id(state, terminal)?;
        Ok(serde_json::json!({
            "action": "send_text",
            "terminal_id": terminal_id,
            "text": text,
        }))
    })
}

/// `okena run <terminal> <command...>`
pub fn cli_run(terminal: &str, command: &[String], wait: bool, timeout_secs: u64) -> i32 {
    let command = command.join(" ");
    if !wait {
        return with_state_post(|state| {
            let terminal_id = resolve::resolve_terminal_id(state, terminal)?;
            Ok(serde_json::json!({
                "action": "run_command",
                "terminal_id": terminal_id,
                "command": command,
            }))
        });
    }

    // --wait: append a completion marker carrying the exit code, then poll the
    // terminal until it appears. The echoed command line shows the literal `%s`
    // (not digits), so matching `TAG:<digits>:END` only fires on the real printf
    // output, never on the echo. Assumes a POSIX-ish shell (bash/zsh/sh).
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let terminal_id = match resolve::resolve_terminal_id(&state, terminal) {
        Ok(tid) => tid,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let tag = format!("{MARKER_PREFIX}{}", std::process::id());
    let full = format!("{command} ; printf '\\n{tag}:%s:END\\n' \"$?\"");
    let body = serde_json::json!({
        "action": "run_command",
        "terminal_id": terminal_id,
        "command": full,
    });
    if let Err(e) = api_action(&token, &body.to_string()) {
        eprintln!("{e}");
        return 1;
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        if std::time::Instant::now() > deadline {
            eprintln!("Timeout after {timeout_secs}s waiting for the command to finish.");
            return 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        let content = match fetch_terminal_content(&token, &terminal_id) {
            Ok(c) => c,
            Err(_) => continue,
        };
        if let Some(code) = parse_done_marker(&content, &tag) {
            // Echo the visible output, dropping every marker/echo line (ours and
            // any left on screen by previous `run --wait` calls).
            for line in content.lines() {
                if !line.contains(MARKER_PREFIX) {
                    println!("{line}");
                }
            }
            if code != 0 {
                eprintln!("Command exited with status {code}.");
            }
            return code;
        }
    }
}

/// Post a `read_content` action and return the terminal's visible content.
pub(crate) fn fetch_terminal_content(token: &str, terminal_id: &str) -> Result<String, String> {
    let body = serde_json::json!({ "action": "read_content", "terminal_id": terminal_id });
    let resp = api_action(token, &body.to_string())?;
    let v: serde_json::Value =
        serde_json::from_str(&resp).map_err(|e| format!("bad read response: {e}"))?;
    Ok(v.get("content")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string())
}

/// Find a completion marker `TAG:<digits>:END` and return the exit code. Only
/// matches when digits are present, so the echoed command line (which carries
/// the literal `%s`) never yields a false positive.
fn parse_done_marker(content: &str, tag: &str) -> Option<i32> {
    let needle = format!("{tag}:");
    let mut rest = content;
    while let Some(idx) = rest.find(&needle) {
        let after = &rest[idx + needle.len()..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && after[digits.len()..].starts_with(":END") {
            return digits.parse().ok();
        }
        rest = &rest[idx + needle.len()..];
    }
    None
}

/// `okena skill show` — print the embedded skill markdown to stdout.
pub fn cli_skill_show() -> i32 {
    print!("{SKILL_MD}");
    0
}

/// `okena skill install [--user|--project]` — write the skill as a Claude Code
/// `SKILL.md`. Defaults to the user scope (`~/.claude/skills/okena`).
pub fn cli_skill_install(_user: bool, project: bool) -> i32 {
    let dir = if project {
        std::path::PathBuf::from(".claude/skills/okena")
    } else {
        match dirs::home_dir() {
            Some(home) => home.join(".claude/skills/okena"),
            None => {
                eprintln!("Could not determine the home directory.");
                return 1;
            }
        }
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("Failed to create {}: {e}", dir.display());
        return 1;
    }
    let path = dir.join("SKILL.md");
    if let Err(e) = std::fs::write(&path, SKILL_MD) {
        eprintln!("Failed to write {}: {e}", path.display());
        return 1;
    }
    println!("{}", path.display());
    0
}

// ── Version updates ─────────────────────────────────────────────────────────

pub fn cli_update_status(json_mode: bool) -> i32 {
    match okena_ext_updater::daemon_client::fetch_status() {
        Ok(snapshot) => {
            if json_mode {
                match serde_json::to_string_pretty(&snapshot) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        eprintln!("Failed to encode update status: {error}");
                        return 1;
                    }
                }
            } else {
                println!(
                    "{}\t{}",
                    snapshot
                        .running_version
                        .as_deref()
                        .unwrap_or(&snapshot.app_version),
                    update_status_label(&snapshot.status)
                );
            }
            0
        }
        Err(error) => {
            eprintln!("Failed to fetch update status: {error}");
            1
        }
    }
}

pub fn cli_update_list(json_mode: bool, quiet: bool) -> i32 {
    match okena_ext_updater::daemon_client::fetch_releases() {
        Ok(catalog) => {
            if json_mode {
                match serde_json::to_string_pretty(&catalog) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        eprintln!("Failed to encode release history: {error}");
                        return 1;
                    }
                }
            } else {
                for release in catalog.releases {
                    if quiet {
                        println!("{}", release.version);
                    } else {
                        let snapshot = release
                            .config_snapshot
                            .as_ref()
                            .map(|snapshot| snapshot.created_at.as_str())
                            .unwrap_or("no-config-snapshot");
                        println!(
                            "{}\t{}\t{}",
                            release.version, release.published_at, snapshot
                        );
                    }
                }
            }
            0
        }
        Err(error) => {
            eprintln!("Failed to fetch release history: {error}");
            1
        }
    }
}

/// Bring the latest release to `ReadyToRestart` (check, download, install as
/// needed), then restart into it when `restart` is set.
pub fn cli_update_install(restart: bool, json_mode: bool) -> i32 {
    use okena_ext_updater::daemon_client;
    use okena_ext_updater::{UpdateStatus, update_version_label};

    let snapshot = match daemon_client::fetch_status() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            eprintln!("Failed to fetch update status: {error}");
            return 1;
        }
    };
    if snapshot.is_homebrew {
        eprintln!("This Okena installation is managed by Homebrew; update it with brew.");
        return 1;
    }
    let current_version = snapshot.app_version.clone();

    let mut checked_at = None;
    let mut install_requested = false;
    let mut snapshot = snapshot;
    // Download + install of a full release, so generous — but a wedged daemon
    // must not pin the terminal for an hour.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15 * 60);
    let poll_interval = std::time::Duration::from_millis(250);
    let mut unreachable_for = std::time::Duration::ZERO;
    let version = loop {
        match &snapshot.status {
            UpdateStatus::ReadyToRestart {
                version, revert, ..
            } => {
                // A daemon that predates the `revert` flag only shows an older semver.
                let staged = okena_ext_updater::checker::parse_release_version(version);
                let current = okena_ext_updater::checker::parse_release_version(&current_version);
                let older = staged
                    .zip(current)
                    .is_some_and(|(staged, current)| staged < current);
                if *revert || older {
                    eprintln!(
                        "A revert to {} is installed and waiting for a restart; `update install` does not restart into an older version.",
                        update_version_label(version)
                    );
                    return 1;
                }
                break version.clone();
            }
            UpdateStatus::Ready { .. } if snapshot.stable_return => {
                eprintln!("Open Settings → Auto Update to confirm the return to Release.");
                return 1;
            }
            UpdateStatus::Ready { .. } if !install_requested => {
                if let Err(error) = daemon_client::request_install() {
                    eprintln!("Failed to start the install: {error}");
                    return 1;
                }
                install_requested = true;
            }
            UpdateStatus::Ready { .. }
            | UpdateStatus::Checking
            | UpdateStatus::Downloading { .. }
            | UpdateStatus::Installing { .. } => {}
            UpdateStatus::Idle | UpdateStatus::Failed { .. } | UpdateStatus::Available { .. }
                if checked_at.is_none() =>
            {
                if let Err(error) = daemon_client::request_check() {
                    eprintln!("Failed to start the update check: {error}");
                    return 1;
                }
                checked_at = Some(std::time::Instant::now());
            }
            // The check may not have started yet when the first poll lands, so
            // `Idle` means "no update" only after a short grace.
            UpdateStatus::Idle
                if checked_at
                    .is_some_and(|at| at.elapsed() >= std::time::Duration::from_secs(3)) =>
            {
                if json_mode {
                    let output = serde_json::json!({
                        "status": "up-to-date",
                        "version": current_version,
                    });
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&output)
                            .unwrap_or_else(|_| output.to_string())
                    );
                } else {
                    println!("up-to-date\t{current_version}");
                }
                return 0;
            }
            UpdateStatus::Idle | UpdateStatus::Available { .. } => {}
            UpdateStatus::Failed { error } => {
                eprintln!("Update failed: {error}");
                return 1;
            }
            UpdateStatus::BrewUpdate { version } => {
                eprintln!("v{version} is available through Homebrew; update it with brew.");
                return 1;
            }
        }
        if std::time::Instant::now() >= deadline {
            eprintln!("Timed out waiting for the update to install.");
            return 1;
        }
        std::thread::sleep(poll_interval);
        match daemon_client::fetch_status() {
            Ok(latest) => {
                unreachable_for = std::time::Duration::ZERO;
                snapshot = latest;
            }
            Err(error) => {
                unreachable_for += poll_interval;
                if unreachable_for >= std::time::Duration::from_secs(15) {
                    eprintln!("Lost contact with the daemon during the update: {error}");
                    return 1;
                }
            }
        }
    };

    if !restart {
        if json_mode {
            let output = serde_json::json!({ "status": "ready-to-restart", "version": version });
            println!(
                "{}",
                serde_json::to_string_pretty(&output).unwrap_or_else(|_| output.to_string())
            );
        } else {
            println!("ready-to-restart\t{version}");
            eprintln!(
                "Run `okena update install --restart` to restart into {}; active terminal sessions will end.",
                update_version_label(&version)
            );
        }
        return 0;
    }

    eprintln!(
        "Restarting into {}; active terminal sessions will end.",
        update_version_label(&version)
    );
    let reply = match daemon_client::request_update_restart() {
        Ok(reply) => reply,
        Err(error) => {
            eprintln!("Update installed, but the restart failed: {error}");
            return 1;
        }
    };
    // Report before the wait: this process may end with the old daemon's
    // terminals. A desktop that reaches this daemon as a user-managed remote
    // is listed too, but only relaunches for its own local daemon.
    if reply.desktops.is_empty() {
        eprintln!("No desktop is attached; restarting the daemon only.");
    } else {
        eprintln!(
            "Asked {} desktop(s) on this host to relaunch.",
            reply.desktops.len()
        );
    }
    if json_mode {
        let output = serde_json::json!({
            "status": "restarting",
            "version": reply.version,
            "daemon_pid": reply.daemon_pid,
            "desktops": reply.desktops,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&output).unwrap_or_else(|_| output.to_string())
        );
    } else {
        for desktop in &reply.desktops {
            println!("desktop\t{}\t{}", desktop.connection_id, desktop.windows);
        }
    }
    if let Err(error) = daemon_client::wait_for_replacement_daemon(reply.daemon_pid) {
        eprintln!("Restart requested, but the new daemon did not come up: {error}");
        return 1;
    }
    if !json_mode {
        println!("restarted\t{}", reply.version);
    }
    0
}

#[allow(clippy::too_many_arguments)]
pub fn cli_update_revert(
    version: &str,
    keep_config: bool,
    dry_run: bool,
    yes: bool,
    restart: bool,
    json_mode: bool,
) -> i32 {
    match okena_ext_updater::daemon_client::fetch_status() {
        Ok(snapshot) if snapshot.is_homebrew => {
            eprintln!(
                "This Okena installation is managed by Homebrew; direct version reverts are disabled."
            );
            return 1;
        }
        Ok(snapshot) => {
            if yes
                && !dry_run
                && let Some(reason) =
                    okena_ext_updater::daemon_client::revert_block_reason(&snapshot.status)
            {
                eprintln!("{reason}");
                return 1;
            }
        }
        Err(error) => {
            eprintln!("Failed to fetch update status: {error}");
            return 1;
        }
    }
    let catalog = match okena_ext_updater::daemon_client::fetch_releases() {
        Ok(catalog) => catalog,
        Err(error) => {
            eprintln!("Failed to fetch release history: {error}");
            return 1;
        }
    };
    let Some(release) = catalog
        .releases
        .iter()
        .find(|release| release.version == version)
    else {
        eprintln!(
            "{} is not in the selected channel history.",
            okena_ext_updater::update_version_label(version)
        );
        return 1;
    };
    if !keep_config && release.config_snapshot.is_none() {
        eprintln!(
            "No config snapshot exists for {}. Re-run with --keep-config to accept the compatibility risk.",
            okena_ext_updater::update_version_label(version)
        );
        return 1;
    }

    let config_action = match &release.config_snapshot {
        Some(snapshot) if !keep_config => serde_json::json!({
            "action": "restore",
            "snapshot_created_at": snapshot.created_at,
        }),
        _ => serde_json::json!({
            "action": "keep-current",
            "warning": "The current configuration may be incompatible with the target version."
        }),
    };
    let plan = serde_json::json!({
        "current_version": catalog.current_version,
        "target_version": release.version,
        "newer": release.newer,
        "legacy_nightly": release.legacy_nightly,
        "asset": release.asset_name,
        "config": config_action,
        "restart_daemon": restart,
    });

    if dry_run {
        if json_mode {
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).unwrap_or_else(|_| plan.to_string())
            );
        } else {
            print_revert_plan(&plan, false);
        }
        return 0;
    }
    if !yes {
        print_revert_plan(&plan, true);
        eprintln!("Re-run with --yes to apply this version change.");
        return 2;
    }

    if let Err(error) =
        okena_ext_updater::daemon_client::request_revert(version, keep_config, catalog.channel)
    {
        eprintln!("Failed to start version change: {error}");
        return 1;
    }
    // Download + install of a full release, so generous — but a wedged daemon
    // must not pin the terminal for an hour.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15 * 60);
    let mut unreachable_for = std::time::Duration::ZERO;
    loop {
        if std::time::Instant::now() >= deadline {
            eprintln!("Timed out waiting for version change.");
            return 1;
        }
        let poll_interval = std::time::Duration::from_millis(250);
        std::thread::sleep(poll_interval);
        match okena_ext_updater::daemon_client::fetch_status() {
            Ok(snapshot) => {
                unreachable_for = std::time::Duration::ZERO;
                match &snapshot.status {
                    okena_ext_updater::UpdateStatus::Checking
                    | okena_ext_updater::UpdateStatus::Downloading { .. }
                    | okena_ext_updater::UpdateStatus::Installing { .. } => continue,
                    okena_ext_updater::UpdateStatus::ReadyToRestart {
                        version: ready_version,
                        ..
                    } if ready_version == version => break,
                    okena_ext_updater::UpdateStatus::Failed { error } => {
                        eprintln!("Version change failed: {error}");
                        return 1;
                    }
                    okena_ext_updater::UpdateStatus::Idle => {
                        eprintln!(
                            "Version change was cancelled. Check the selected update channel before retrying."
                        );
                        return 1;
                    }
                    status => {
                        eprintln!(
                            "Version change stopped in unexpected state: {}",
                            update_status_label(status)
                        );
                        return 1;
                    }
                }
            }
            Err(error) => {
                unreachable_for += poll_interval;
                if unreachable_for >= std::time::Duration::from_secs(15) {
                    eprintln!("Lost contact with the daemon during the version change: {error}");
                    return 1;
                }
            }
        }
    }

    if restart {
        eprintln!("Restarting the daemon; active terminal sessions will end.");
        if let Err(error) = okena_ext_updater::daemon_client::restart_daemon_and_wait() {
            eprintln!("Version changed, but daemon restart failed: {error}");
            return 1;
        }
    }

    let status = if !restart {
        "ready-to-restart"
    } else if release.newer {
        "installed"
    } else {
        "reverted"
    };
    if json_mode {
        let output = serde_json::json!({
            "status": status,
            "version": version,
            "config": config_action,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&output).unwrap_or_else(|_| output.to_string())
        );
    } else {
        println!("{status}\t{version}");
    }
    0
}

fn print_revert_plan(plan: &serde_json::Value, diagnostic: bool) {
    let current = plan["current_version"].as_str().unwrap_or("unknown");
    let target = plan["target_version"].as_str().unwrap_or("unknown");
    let mut lines = vec![format!(
        "Binary: {} -> {}",
        okena_ext_updater::update_version_label(current),
        okena_ext_updater::update_version_label(target)
    )];
    let action = if plan["newer"] == true {
        "Install"
    } else {
        "Revert"
    };
    lines.push(format!("Action: {action}"));
    if plan["legacy_nightly"] == true {
        lines.push(
            "After restart, this nightly reports its base version and checks only for stable releases."
                .to_string(),
        );
    }
    if plan["config"]["action"] == "restore" {
        lines.push(format!(
            "Config: restore snapshot from {}",
            plan["config"]["snapshot_created_at"]
                .as_str()
                .unwrap_or("unknown")
        ));
    } else {
        lines.push("Config: keep current configuration (may be incompatible)".to_string());
    }
    if plan["restart_daemon"].as_bool().unwrap_or(false) {
        lines.push("Daemon: restart and end active terminal sessions".to_string());
    }
    for line in lines {
        if diagnostic {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    }
}

fn update_status_label(status: &okena_ext_updater::UpdateStatus) -> String {
    match status {
        okena_ext_updater::UpdateStatus::Idle => "idle".to_string(),
        okena_ext_updater::UpdateStatus::Checking => "checking".to_string(),
        okena_ext_updater::UpdateStatus::Available { version, .. } => {
            format!("available:{version}")
        }
        okena_ext_updater::UpdateStatus::Downloading { version, progress } => {
            format!("downloading:{version}:{progress}%")
        }
        okena_ext_updater::UpdateStatus::Ready { version, .. } => {
            format!("ready:{version}")
        }
        okena_ext_updater::UpdateStatus::Installing { version } => {
            format!("installing:{version}")
        }
        okena_ext_updater::UpdateStatus::ReadyToRestart { version, .. } => {
            format!("ready-to-restart:{version}")
        }
        okena_ext_updater::UpdateStatus::BrewUpdate { version } => {
            format!("brew-update:{version}")
        }
        okena_ext_updater::UpdateStatus::Failed { error } => format!("failed:{error}"),
    }
}

// ── Settings / theme / command palette ───────────────────────────────────────

/// Authenticate and POST an action body, returning the raw response.
fn post_action_body(body: &serde_json::Value) -> Result<String, String> {
    let token = ensure_token()?;
    api_action(&token, &body.to_string())
}

/// Pretty-print a JSON response (raw fallback on parse failure).
fn print_json_pretty(raw: &str) {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(v) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&v).unwrap_or_else(|_| raw.to_string())
            )
        }
        Err(_) => println!("{}", raw.trim()),
    }
}

/// POST an action and pretty-print the JSON response.
fn post_and_print(body: serde_json::Value) -> i32 {
    match post_action_body(&body) {
        Ok(resp) => {
            print_json_pretty(&resp);
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Navigate a dotted key path (`sidebar.width`) into a JSON value.
fn navigate_json<'a>(v: &'a serde_json::Value, dotted: &str) -> Option<&'a serde_json::Value> {
    let mut cur = v;
    for part in dotted.split('.') {
        cur = cur.get(part)?;
    }
    Some(cur)
}

/// Build a nested object patch from a dotted key (`a.b` + v → `{"a":{"b":v}}`).
fn nested_patch(dotted: &str, value: serde_json::Value) -> serde_json::Value {
    let mut node = value;
    for key in dotted.split('.').rev() {
        node = serde_json::json!({ key: node });
    }
    node
}

/// `okena settings show [key]`
pub fn cli_settings_show(key: Option<&str>) -> i32 {
    let body = serde_json::json!({ "action": "get_settings" });
    let resp = match post_action_body(&body) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match key {
        None => {
            print_json_pretty(&resp);
            0
        }
        Some(k) => {
            let v: serde_json::Value = match serde_json::from_str(&resp) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("bad response: {e}");
                    return 1;
                }
            };
            match navigate_json(&v, k) {
                Some(found) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(found).unwrap_or_default()
                    );
                    0
                }
                None => {
                    eprintln!("No such setting: {k}");
                    1
                }
            }
        }
    }
}

/// `okena settings schema`
pub fn cli_settings_schema() -> i32 {
    post_and_print(serde_json::json!({ "action": "get_settings_schema" }))
}

/// `okena settings set <key> <value>`
pub fn cli_settings_set(key: &str, value: &str) -> i32 {
    // Parse the value as JSON; bare text falls back to a JSON string.
    let parsed: serde_json::Value = serde_json::from_str(value)
        .unwrap_or_else(|_| serde_json::Value::String(value.to_string()));
    let patch = nested_patch(key, parsed);
    let body = serde_json::json!({ "action": "set_settings", "patch": patch });
    match post_action_body(&body) {
        Ok(_) => {
            println!("ok");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// `okena theme list [--json]`
pub fn cli_theme_list(json_mode: bool) -> i32 {
    let body = serde_json::json!({ "action": "get_themes" });
    let resp = match post_action_body(&body) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if json_mode {
        print_json_pretty(&resp);
        return 0;
    }
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap_or(serde_json::Value::Null);
    if let Some(arr) = v.get("themes").and_then(|t| t.as_array()) {
        for t in arr {
            let s = |k: &str| match t.get(k) {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            let active = if t.get("active").and_then(|a| a.as_bool()).unwrap_or(false) {
                "*"
            } else {
                ""
            };
            // id \t name \t kind \t is_dark \t active
            println!(
                "{}\t{}\t{}\t{}\t{}",
                s("id"),
                s("name"),
                s("kind"),
                s("is_dark"),
                active
            );
        }
    }
    0
}

/// `okena theme show [id]`
pub fn cli_theme_show(id: Option<&str>) -> i32 {
    let mut body = serde_json::json!({ "action": "get_theme" });
    if let Some(i) = id {
        body["id"] = serde_json::Value::String(i.to_string());
    }
    post_and_print(body)
}

/// `okena theme set <id>`
pub fn cli_theme_set(id: &str) -> i32 {
    post_and_print(serde_json::json!({ "action": "set_theme", "id": id }))
}

/// `okena theme save <id> [json]` — JSON from the arg, or stdin when omitted / `-`.
pub fn cli_theme_save(id: &str, json: Option<&str>, activate: bool) -> i32 {
    let raw = match json {
        Some("-") | None => {
            let mut s = String::new();
            if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s) {
                eprintln!("Failed to read stdin: {e}");
                return 1;
            }
            s
        }
        Some(s) => s.to_string(),
    };
    let config: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Invalid theme JSON: {e}");
            return 1;
        }
    };
    let body = serde_json::json!({
        "action": "save_custom_theme",
        "id": id,
        "config": config,
        "activate": activate,
    });
    post_and_print(body)
}

/// `okena command list [--json]`
pub fn cli_command_list(json_mode: bool) -> i32 {
    let body = serde_json::json!({ "action": "list_actions" });
    let resp = match post_action_body(&body) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if json_mode {
        print_json_pretty(&resp);
        return 0;
    }
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap_or(serde_json::Value::Null);
    if let Some(arr) = v.get("actions").and_then(|a| a.as_array()) {
        if arr.is_empty() {
            // The headless daemon (okena-daemon) has no GUI action registry, so
            // it returns an empty list. Explain it on stderr (stdout stays empty
            // for clean parsing) so an empty result isn't mistaken for an error
            // or a parse failure — mirrors `command run`'s explicit rejection.
            eprintln!(
                "No actions available — the command palette requires a running GUI window and is unavailable when connected to a headless daemon."
            );
            return 0;
        }
        for a in arr {
            let g = |k: &str| a.get(k).and_then(|x| x.as_str()).unwrap_or("");
            // category \t name \t description
            println!("{}\t{}\t{}", g("category"), g("name"), g("description"));
        }
    }
    0
}

/// `okena command run <name> [--window]`
pub fn cli_command_run(name: &str, window: Option<&str>) -> i32 {
    let mut body = serde_json::json!({ "action": "invoke_action", "action_name": name });
    if let Some(w) = window {
        body["window"] = serde_json::Value::String(w.to_string());
    }
    match post_action_body(&body) {
        Ok(_) => {
            println!("ok");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// `okena key <terminal> <key>`
pub fn cli_key(terminal: &str, key: &str) -> i32 {
    let key_name = match map_special_key(key) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    with_state_post(|state| {
        let terminal_id = resolve::resolve_terminal_id(state, terminal)?;
        Ok(serde_json::json!({
            "action": "send_special_key",
            "terminal_id": terminal_id,
            "key": key_name,
        }))
    })
}

/// `okena read <terminal> [--scrollback <n>] [--json]`
pub fn cli_read(terminal: &str, scrollback: Option<std::num::NonZeroU32>, json_mode: bool) -> i32 {
    let token = match ensure_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let state = match fetch_state(&token) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let terminal_id = match resolve::resolve_terminal_id(&state, terminal) {
        Ok(tid) => tid,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mut body = serde_json::json!({ "action": "read_content", "terminal_id": terminal_id });
    // Only when asked: a daemon without the field rejects it, even as null.
    if let Some(rows) = scrollback {
        body["scrollback"] = rows.get().into();
    }
    match api_action(&token, &body.to_string()) {
        Ok(resp) => {
            if json_mode {
                println!("{}", resp.trim());
            } else {
                let v: serde_json::Value =
                    serde_json::from_str(&resp).unwrap_or(serde_json::Value::Null);
                match v.get("content").and_then(|c| c.as_str()) {
                    Some(content) => println!("{content}"),
                    None => println!("{}", resp.trim()),
                }
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_unverified_teardown_exits_retryable() {
        let unverified = format!(
            "Server returned 400 Bad Request: terminal teardown did not release the worktree: \
             processes of terminal(s) t1 {}; checkout preserved",
            okena_core::api::TEARDOWN_UNVERIFIED
        );
        assert_eq!(super::action_error_exit_code(&unverified), 75);
        assert_eq!(
            super::action_error_exit_code("Server returned 400 Bad Request: project not found"),
            1
        );
    }

    #[test]
    fn ai_account_lines_carry_login_times_and_state() {
        use super::{ai_account_json, ai_account_line};
        let now_ms = 40 * 86_400_000;
        let account = okena_core::ai_proxy::AiAccount {
            id: "acc1".into(),
            label: "Work\tMax".into(),
            email: Some("someone@example.com".into()),
            plan: Some("max".into()),
            rate_limit_tier: None,
            enabled: true,
            needs_login: false,
            cooldown_until_ms: None,
            five_hour: None,
            seven_day: None,
            requests: 3,
            last_used_ms: None,
            logged_in_ms: Some(now_ms - 26 * 86_400_000),
            refreshed_ms: Some(now_ms - 1_500),
        };
        assert_eq!(
            ai_account_line(&account, now_ms),
            "acc1\tWork Max\tsomeone@example.com\t1209600\t3455998\texpiring"
        );
        let json = ai_account_json(&account, now_ms);
        assert_eq!(json["state"], "expiring");
        assert_eq!(json["login_age_days"], 26);

        let unknown = okena_core::ai_proxy::AiAccount {
            email: None,
            logged_in_ms: None,
            refreshed_ms: None,
            needs_login: true,
            ..account
        };
        assert_eq!(
            ai_account_line(&unknown, now_ms),
            "acc1\tWork Max\t\t\t\trejected"
        );
    }

    #[test]
    fn usage_lines_one_per_window_or_status() {
        use okena_core::api::{
            ApiProviderUsage, ApiUsage, ApiUsageProvider, ApiUsageStatus, ApiUsageWindow,
            ApiUsageWindowKind,
        };
        let mut claude = ApiProviderUsage::empty(ApiUsageProvider::Claude, ApiUsageStatus::Ok);
        claude.windows.push(ApiUsageWindow {
            id: "five_hour".into(),
            label: "Session".into(),
            kind: ApiUsageWindowKind::FiveHour,
            used_percent: 41.6,
            window_seconds: 18000.0,
            reset_at: Some(1_782_371_508.4),
            active: true,
            history: Vec::new(),
        });
        let mut codex =
            ApiProviderUsage::empty(ApiUsageProvider::Codex, ApiUsageStatus::NoCredentials);
        codex.error = Some("signed out".into());
        let usage = ApiUsage {
            providers: vec![claude, codex],
            working_days: vec![0, 1, 2, 3, 4, 5, 6],
            generated_at: 0.0,
        };
        assert_eq!(
            super::usage_lines(&usage, 0),
            vec![
                "claude\tok\tfive_hour\t42\t1782371508".to_string(),
                "codex\tno_credentials\tsigned out".to_string(),
            ]
        );
    }

    #[test]
    fn usage_lines_show_a_published_pool_instead_of_the_login() {
        use okena_core::api::{
            ApiPool, ApiPoolAccount, ApiPoolAmount, ApiPoolNonstop, ApiPoolPace, ApiPoolToday,
            ApiProviderUsage, ApiUsage, ApiUsageProvider, ApiUsageStatus, ApiUsageWindow,
            ApiUsageWindowKind,
        };
        let amount = |hours: f64| ApiPoolAmount {
            work_seconds: hours * 3600.0,
            account_week_percent: 0.0,
        };
        let window = |id: &str, kind, used_percent| ApiUsageWindow {
            id: id.into(),
            label: id.into(),
            kind,
            used_percent,
            window_seconds: 0.0,
            reset_at: None,
            active: true,
            history: Vec::new(),
        };
        let mut claude = ApiProviderUsage::empty(ApiUsageProvider::Claude, ApiUsageStatus::Ok);
        claude
            .windows
            .push(window("five_hour", ApiUsageWindowKind::FiveHour, 99.0));
        claude.pool = Some(ApiPool {
            today: ApiPoolToday {
                left: amount(-0.75),
                used: amount(4.0),
                safe_per_day: amount(3.25),
                off_day: amount(0.0),
                runs_short_at: None,
                runs_short_before: None,
                runs_out_at_recent_pace: None,
            },
            nonstop: ApiPoolNonstop::Lasts {
                work_seconds: 3.0 * 3600.0 + 600.0,
            },
            pace: ApiPoolPace {
                session_fill_seconds: 3600.0,
                session_week_percent: 10.0,
                from_history: true,
            },
            accounts: vec![
                ApiPoolAccount {
                    id: "a".into(),
                    label: "work".into(),
                    tier: Some("Max 5x".into()),
                    blocked: None,
                    blocked_until: None,
                    used_today_percent: 3.0,
                    windows: vec![
                        window("seven_day", ApiUsageWindowKind::Weekly, 12.4),
                        window("five_hour", ApiUsageWindowKind::FiveHour, 41.6),
                    ],
                },
                ApiPoolAccount {
                    id: "b".into(),
                    label: "home".into(),
                    tier: None,
                    blocked: Some("7d limit".into()),
                    blocked_until: Some(1_782_371_508.4),
                    used_today_percent: 0.0,
                    windows: vec![window("seven_day", ApiUsageWindowKind::Weekly, 100.0)],
                },
            ],
        });
        let usage = ApiUsage {
            providers: vec![claude],
            working_days: vec![0, 1, 2, 3, 4, 5, 6],
            generated_at: 0.0,
        };
        assert_eq!(
            super::usage_lines(&usage, 0),
            vec![
                "claude\tpool\ttoday\t45m over".to_string(),
                "claude\tpool\tnonstop\t3h10m".to_string(),
                "claude\taccount\twork\tMax 5x\t42\t12\t\t".to_string(),
                "claude\taccount\thome\t\t\t100\t7d limit\t1782371508".to_string(),
            ]
        );
    }

    use super::parse_done_marker;

    #[test]
    fn done_marker_matches_only_real_output() {
        let tag = "OKENADONE_42";
        // The echoed command line carries the literal `%s` — must NOT match.
        let echo = "okena $ make ; printf '\\nOKENADONE_42:%s:END\\n' \"$?\"";
        assert_eq!(parse_done_marker(echo, tag), None);
        // The actual printf output carries digits — matches.
        assert_eq!(parse_done_marker("OKENADONE_42:0:END", tag), Some(0));
        assert_eq!(
            parse_done_marker("noise\nOKENADONE_42:130:END\n$", tag),
            Some(130)
        );
        // Echo line followed by the real result line: still resolves the result.
        let both = format!("{echo}\nOKENADONE_42:7:END\nokena $ ");
        assert_eq!(parse_done_marker(&both, tag), Some(7));
        // Absent / wrong tag.
        assert_eq!(parse_done_marker("nothing here", tag), None);
        assert_eq!(parse_done_marker("OKENADONE_99:0:END", tag), None);
    }
}
