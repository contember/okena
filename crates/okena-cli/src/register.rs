use crate::{CliConfig, cli_config_path, discover_server, register_once, save_cli_config};
use okena_remote_server::local;
use okena_workspace::persistence::config_dir;

/// Register a CLI token in place of `rejected`, the `cli.json` token the server
/// refused (`None` when there was none). Returns the token another command
/// registered meanwhile instead of minting a second one.
pub fn register_replacing(rejected: Option<&str>) -> Result<String, String> {
    register_once(&cli_config_path(), rejected, register)
}

/// Register a CLI token by minting one against the local `remote_secret`, then
/// notifying any running server to reload. Returns the plaintext bearer token.
fn register() -> Result<String, String> {
    // Mint a token authorized by read access to the local 0600 `remote_secret`.
    let minted = local::mint_local_token()?;

    // Notify a running server to reload tokens (loopback-only route). A server
    // that isn't running yet will pick the token up from disk at startup.
    if let Ok(server) = discover_server()
        && let Ok((client, url)) = server.client_and_url("/v1/auth/reload")
    {
        let _ = client
            .post(&url)
            .timeout(std::time::Duration::from_secs(5))
            .send();
    }

    // Save only after the reload: a command reading cli.json without the lock
    // would otherwise get a 401 for the new token and register another one.
    save_cli_config(&CliConfig {
        token: minted.token.clone(),
        token_id: Some(minted.token_id),
        registered_at: minted.created_at,
    })?;

    eprintln!(
        "Registered CLI access. Token saved to {}",
        config_dir().join("cli.json").display()
    );

    Ok(minted.token)
}
