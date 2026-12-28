#![cfg_attr(not(test), warn(clippy::unwrap_used, clippy::expect_used))]

pub mod backend;
pub mod connection;
pub mod manager;

pub use manager::RemoteConnectionManager;

/// What the desktop calls itself when it pairs with another host.
pub fn desktop_client_header() -> String {
    use okena_core::client_label::{ClientKind, client_header};
    use sysinfo::System;

    let name = if cfg!(target_os = "macos") {
        // `System::name` is the kernel's, "Darwin".
        "macOS".to_string()
    } else {
        System::name().unwrap_or_default()
    };
    let version = System::os_version().unwrap_or_default();
    client_header(ClientKind::Desktop, &format!("{name} {version}"))
}
