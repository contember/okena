//! `okena processes …`: the daemon's orphaned-process sweep. See
//! `docs/reference/process-sweep.md`.
//!
//! `orphans` posts `sweep_processes` (`dry_run` unless `--kill`) and prints
//! what the daemon selected; the selection itself runs in the daemon.

use crate::{api_action, ensure_token};
use serde_json::{Value, json};

/// One field of a tab-separated line: tabs and newlines would split it.
fn field(value: &Value) -> String {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    text.replace(['\t', '\n', '\r'], " ")
}

/// Text lines for a `sweep_processes` reply. Dry run: one
/// `pid<TAB>name<TAB>cwd<TAB>args` line per candidate. Kill:
/// `pid<TAB>outcome<TAB>name<TAB>cwd<TAB>args` per handled process.
fn orphan_lines(reply: &Value) -> Vec<String> {
    let rows = |key: &str| {
        reply
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let dry_run = reply
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if dry_run {
        rows("candidates")
            .iter()
            .map(|p| {
                let args = match p.get("argv").and_then(Value::as_array) {
                    Some(argv) if !argv.is_empty() => argv
                        .iter()
                        .map(|a| a.as_str().unwrap_or_default().to_string())
                        .collect::<Vec<_>>()
                        .join(" "),
                    _ => field(&p["name"]),
                };
                format!(
                    "{}\t{}\t{}\t{}",
                    field(&p["pid"]),
                    field(&p["name"]),
                    field(&p["cwd"]),
                    field(&Value::String(args))
                )
            })
            .collect()
    } else {
        rows("killed")
            .iter()
            .map(|p| {
                format!(
                    "{}\t{}\t{}\t{}\t{}",
                    field(&p["pid"]),
                    field(&p["outcome"]),
                    field(&p["name"]),
                    field(&p["cwd"]),
                    field(&p["args"])
                )
            })
            .collect()
    }
}

/// `okena processes orphans [--kill] [--json]`
pub fn cli_processes_orphans(kill: bool, json_mode: bool) -> i32 {
    let token = match ensure_token() {
        Ok(token) => token,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let body = json!({ "action": "sweep_processes", "dry_run": !kill }).to_string();
    let reply = match api_action(&token, &body) {
        Ok(reply) => reply,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let reply: Value = match serde_json::from_str(&reply) {
        Ok(value) => value,
        Err(e) => {
            eprintln!("Invalid sweep response: {e}");
            return 1;
        }
    };
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&reply).unwrap_or_else(|_| reply.to_string())
        );
        return 0;
    }
    let lines = orphan_lines(&reply);
    for line in &lines {
        println!("{line}");
    }
    let count = reply
        .get("candidates")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if !kill && count > 0 {
        eprintln!("{count} orphaned process(es); pass --kill to stop them");
    } else if count == 0 {
        eprintln!("no orphaned processes");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_lines_list_candidates() {
        let reply = json!({
            "dry_run": true,
            "candidates": [
                {"pid": 42, "name": "node", "cwd": "/code/app-wt/gone",
                 "argv": ["node", "server.js", "--port\t3000"]},
                {"pid": 43, "name": "workerd", "cwd": null, "argv": []}
            ],
            "killed": []
        });
        assert_eq!(
            orphan_lines(&reply),
            vec![
                "42\tnode\t/code/app-wt/gone\tnode server.js --port 3000".to_string(),
                "43\tworkerd\t\tworkerd".to_string(),
            ]
        );
    }

    #[test]
    fn kill_lines_carry_the_outcome() {
        let reply = json!({
            "dry_run": false,
            "candidates": [{"pid": 42}],
            "killed": [{"pid": 42, "outcome": "killed", "name": "node",
                        "cwd": "/code/app-wt/gone", "args": "node server.js"}]
        });
        assert_eq!(
            orphan_lines(&reply),
            vec!["42\tkilled\tnode\t/code/app-wt/gone\tnode server.js".to_string()]
        );
    }
}
