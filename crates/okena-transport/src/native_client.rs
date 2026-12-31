use okena_core::client_label::{ClientKind, client_header};
use sysinfo::System;

/// What a client running on a computer says about itself when it pairs or
/// refreshes its token.
pub fn native_client_header(kind: ClientKind) -> String {
    let name = if cfg!(target_os = "macos") {
        // `System::name` is the kernel's, "Darwin".
        "macOS".to_string()
    } else {
        System::name().unwrap_or_default()
    };
    let version = System::os_version().unwrap_or_default();
    client_header(kind, &format!("{name} {version}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use okena_core::client_label::client_label;

    #[test]
    fn a_native_client_names_its_system() {
        for (kind, start) in [
            (ClientKind::Desktop, "Desktop \u{b7} "),
            (ClientKind::Terminal, "Terminal \u{b7} "),
            (ClientKind::Cli, "CLI \u{b7} "),
        ] {
            let label = client_label(&native_client_header(kind)).unwrap();
            assert!(label.starts_with(start), "{label}");
        }
    }
}
