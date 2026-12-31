//! What a client says about itself when it pairs or refreshes its token, for the
//! paired-device list.
//!
//! Sent as a header, not in the pairing body: older servers reject a body with
//! unknown fields. It is display text only; no permission may depend on it.

/// Header of `POST /v1/pair` and `POST /v1/refresh` holding [`client_header`].
pub const CLIENT_HEADER: &str = "x-okena-client";

const MAX_OS_LEN: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientKind {
    Desktop,
    Mobile,
    Web,
    Terminal,
    Cli,
}

impl ClientKind {
    const ALL: [Self; 5] = [
        Self::Desktop,
        Self::Mobile,
        Self::Web,
        Self::Terminal,
        Self::Cli,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Mobile => "Mobile",
            Self::Web => "Web",
            Self::Terminal => "Terminal",
            Self::Cli => "CLI",
        }
    }
}

/// The header value for a client, e.g. `mobile; Android 15`. `os` may be empty.
pub fn client_header(kind: ClientKind, os: &str) -> String {
    let kind = kind.label().to_ascii_lowercase();
    match clean_os(os) {
        Some(os) => format!("{kind}; {os}"),
        None => kind,
    }
}

/// Read an untrusted header value into the text to store and show, e.g.
/// `Mobile · Android 15`. A known kind always leads, so a label cannot pass
/// for another device's `Device <id>`.
pub fn client_label(header: &str) -> Option<String> {
    let (kind, os) = header.split_once(';').unwrap_or((header, ""));
    let kind = ClientKind::ALL
        .into_iter()
        .map(ClientKind::label)
        .find(|label| label.eq_ignore_ascii_case(kind.trim()))?;
    Some(match clean_os(os) {
        Some(os) => format!("{kind} \u{b7} {os}"),
        None => kind.to_string(),
    })
}

fn clean_os(os: &str) -> Option<String> {
    let printable: String = os
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .collect();
    let mut os = printable.split_whitespace().collect::<Vec<_>>().join(" ");
    os.truncate(MAX_OS_LEN);
    let os = os.trim_end();
    (!os.is_empty()).then(|| os.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_header_reads_back_as_its_label() {
        for (kind, os, label) in [
            (ClientKind::Mobile, "Android 15", "Mobile \u{b7} Android 15"),
            (
                ClientKind::Desktop,
                "Windows 11 (26100)",
                "Desktop \u{b7} Windows 11 (26100)",
            ),
            (ClientKind::Web, "", "Web"),
            (ClientKind::Cli, "Windows 11", "CLI \u{b7} Windows 11"),
        ] {
            assert_eq!(
                client_label(&client_header(kind, os)).as_deref(),
                Some(label)
            );
        }
    }

    #[test]
    fn partial_details_are_shown_and_nothing_else() {
        assert_eq!(client_label("MOBILE").as_deref(), Some("Mobile"));
        assert_eq!(client_label("Mobile; ").as_deref(), Some("Mobile"));
        assert_eq!(client_label("fridge; Device 1a2b3c4d"), None);
        assert_eq!(client_label(" ; "), None);
        assert_eq!(client_label(""), None);
    }

    #[test]
    fn a_hostile_value_stays_one_short_printable_line() {
        let hostile = format!("mobile; a\n\u{202e}b\u{7}  c {}", "x".repeat(5000));
        let label = client_label(&hostile).unwrap();
        assert!(label.starts_with("Mobile \u{b7} ab c xxx"), "{label}");
        assert_eq!(
            label.chars().count(),
            "Mobile \u{b7} ".chars().count() + MAX_OS_LEN
        );
    }
}
