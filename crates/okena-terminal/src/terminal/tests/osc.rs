use super::super::Terminal;
use super::super::TerminalNotification;
use super::super::app_version::set_app_version;
use super::super::osc_sidecar::parse_osc7_file_uri;
use super::super::types::{PromptMarkKind, TerminalProgress, TerminalProgressState, TerminalSize};
use super::{CapturingTransport, NullTransport};
use std::sync::Arc;

#[test]
fn test_osc_title_set() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "test-id".to_string(),
        TerminalSize::default(),
        transport,
        "/tmp".to_string(),
    );

    // Feed OSC 0 (set title) sequence: ESC ] 0 ; MOJE_JMENO BEL
    let osc_data = b"\x1b]0;MOJE_JMENO\x07";
    terminal.process_output(osc_data);

    assert_eq!(terminal.title(), Some("MOJE_JMENO".to_string()));
}

#[test]
fn title_stamp_changes_only_with_the_title_and_is_unique_across_terminals() {
    let new_terminal = || {
        Terminal::new(
            "test-id".to_string(),
            TerminalSize::default(),
            Arc::new(NullTransport),
            "/tmp".to_string(),
        )
    };
    let terminal = new_terminal();
    assert_eq!(terminal.title_stamp(), 0);

    terminal.process_output(b"\x1b]0;working\x07");
    let first = terminal.title_stamp();
    assert_ne!(first, 0);

    // The same title again, or ordinary output, is not a change.
    terminal.process_output(b"\x1b]2;working\x1b\\plain text");
    assert_eq!(terminal.title_stamp(), first);

    terminal.process_output(b"\x1b]0;done\x07");
    let second = terminal.title_stamp();
    assert_ne!(second, first);

    // A replacement terminal reaching the same title still gets its own stamp.
    let replacement = new_terminal();
    replacement.process_output(b"\x1b]0;done\x07");
    assert_ne!(replacement.title_stamp(), 0);
    assert_ne!(replacement.title_stamp(), second);
}

#[test]
fn test_osc_title_with_surrounding_data() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "test-id".to_string(),
        TerminalSize::default(),
        transport,
        "/tmp".to_string(),
    );

    // Simulate what dtach sends: clear screen + OSC title + some output
    let data = b"\x1b[H\x1b[J\x1b]0;MOJE_JMENO\x07DONE\r\n";
    terminal.process_output(data);

    assert_eq!(terminal.title(), Some("MOJE_JMENO".to_string()));
}

#[test]
fn test_osc_title_split_across_chunks() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "test-id".to_string(),
        TerminalSize::default(),
        transport,
        "/tmp".to_string(),
    );

    // Split the OSC sequence across two process_output calls
    terminal.process_output(b"\x1b]0;MOJE");
    assert_eq!(terminal.title(), None); // Not complete yet

    terminal.process_output(b"_JMENO\x07");
    assert_eq!(terminal.title(), Some("MOJE_JMENO".to_string()));
}

#[test]
fn test_osc7_reports_cwd() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "test-id".to_string(),
        TerminalSize::default(),
        transport,
        "/tmp".to_string(),
    );

    assert_eq!(terminal.reported_cwd(), None);
    assert_eq!(terminal.current_cwd(), "/tmp");

    terminal.process_output(b"\x1b]7;file://myhost/home/matej/projects/okena\x1b\\");

    assert_eq!(
        terminal.reported_cwd().as_deref(),
        Some("/home/matej/projects/okena"),
    );
    assert_eq!(terminal.current_cwd(), "/home/matej/projects/okena");
}

#[test]
fn test_osc7_percent_decoded() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]7;file:///home/user/My%20Projects/foo%20bar\x07");

    assert_eq!(
        terminal.reported_cwd().as_deref(),
        Some("/home/user/My Projects/foo bar"),
    );
}

#[test]
fn test_osc7_empty_host() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]7;file:///home/user\x07");

    assert_eq!(terminal.reported_cwd().as_deref(), Some("/home/user"));
}

#[test]
fn test_osc7_split_across_chunks() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]7;file:///home");
    assert_eq!(terminal.reported_cwd(), None);

    terminal.process_output(b"/user/proj\x07");
    assert_eq!(terminal.reported_cwd().as_deref(), Some("/home/user/proj"));
}

#[test]
fn test_osc7_updates_on_cd() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]7;file:///a\x07");
    assert_eq!(terminal.reported_cwd().as_deref(), Some("/a"));

    terminal.process_output(b"\x1b]7;file:///b/c\x07");
    assert_eq!(terminal.reported_cwd().as_deref(), Some("/b/c"));
}

#[test]
fn test_osc7_invalid_scheme_ignored() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]7;http://example/x\x07");
    assert_eq!(terminal.reported_cwd(), None);
}

#[test]
fn test_osc1337_current_dir_bel_terminated() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    assert_eq!(terminal.reported_cwd(), None);

    // iTerm2 shell integration: OSC 1337 ; CurrentDir=<raw path> BEL. The path
    // is a plain filesystem path — no file:// scheme, no percent-encoding.
    terminal.process_output(b"\x1b]1337;CurrentDir=/home/matej/projects/okena\x07");

    assert_eq!(
        terminal.reported_cwd().as_deref(),
        Some("/home/matej/projects/okena"),
    );
    assert_eq!(terminal.current_cwd(), "/home/matej/projects/okena");
}

#[test]
fn test_osc1337_current_dir_st_terminated() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // ST-terminated form (ESC \) is equally valid.
    terminal.process_output(b"\x1b]1337;CurrentDir=/var/www\x1b\\");

    assert_eq!(terminal.reported_cwd().as_deref(), Some("/var/www"));
}

#[test]
fn test_osc1337_empty_current_dir_ignored() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // An empty / whitespace-only path must not overwrite the cwd.
    terminal.process_output(b"\x1b]1337;CurrentDir=\x07");
    terminal.process_output(b"\x1b]1337;CurrentDir=   \x07");

    assert_eq!(terminal.reported_cwd(), None);
}

#[test]
fn test_osc1337_non_current_dir_subcommand_ignored() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // 1337 carries many subcommands; only CurrentDir is ours. RemoteHost (and
    // the rest) must leave the cwd untouched.
    terminal.process_output(b"\x1b]1337;RemoteHost=matej@myhost\x07");

    assert_eq!(terminal.reported_cwd(), None);
}

#[test]
fn test_parse_osc7_file_uri() {
    assert_eq!(
        parse_osc7_file_uri("file:///home/user").as_deref(),
        Some("/home/user"),
    );
    assert_eq!(
        parse_osc7_file_uri("file://host/home/user").as_deref(),
        Some("/home/user"),
    );
    assert_eq!(
        parse_osc7_file_uri("file:///path/with%20space").as_deref(),
        Some("/path/with space"),
    );
    assert_eq!(parse_osc7_file_uri("http://example/x"), None);
    assert_eq!(parse_osc7_file_uri("file://host-without-path"), None);
}

#[test]
fn test_osc_title_reset() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "test-id".to_string(),
        TerminalSize::default(),
        transport,
        "/tmp".to_string(),
    );

    // Set title
    terminal.process_output(b"\x1b]0;MOJE_JMENO\x07");
    assert_eq!(terminal.title(), Some("MOJE_JMENO".to_string()));

    // Reset title (OSC 0 with empty string => set_title(None) in alacritty)
    terminal.process_output(b"\x1b]0;\x07");
    // After reset, title should be cleared or set to empty
    let title = terminal.title();
    assert!(
        title.is_none() || title.as_deref() == Some(""),
        "title should be empty or None, got: {:?}",
        title
    );
}

/// A title-less notification, the shape `OSC 9` produces.
fn body(text: &str) -> TerminalNotification {
    TerminalNotification {
        title: None,
        body: text.to_string(),
    }
}

#[test]
fn test_osc9_notification_collected() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9;Build complete\x07");

    let pending = terminal.take_pending_notifications();
    assert_eq!(pending, vec![body("Build complete")]);
    // Second drain is empty (consumed).
    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn test_osc9_multiple_notifications_queued() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9;first\x07\x1b]9;second\x07");

    assert_eq!(
        terminal.take_pending_notifications(),
        vec![body("first"), body("second")],
    );
}

#[test]
fn test_osc9_empty_message_ignored() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // Empty body should not queue a blank toast.
    terminal.process_output(b"\x1b]9;\x07");
    terminal.process_output(b"\x1b]9;   \x07");

    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn test_osc9_split_across_chunks() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9;Long ");
    assert!(terminal.take_pending_notifications().is_empty());
    terminal.process_output(b"running job done\x07");

    assert_eq!(
        terminal.take_pending_notifications(),
        vec![body("Long running job done")],
    );
}

#[test]
fn test_osc9_st_terminator() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // ST-terminated form (ESC \) is equally valid.
    terminal.process_output(b"\x1b]9;hello\x1b\\");

    assert_eq!(terminal.take_pending_notifications(), vec![body("hello")],);
}

#[test]
fn test_osc9_4_st1_sets_normal_progress() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    assert_eq!(terminal.progress(), None);

    // OSC 9 ; 4 ; 1 ; 42 → normal progress at 42%.
    terminal.process_output(b"\x1b]9;4;1;42\x07");

    assert_eq!(
        terminal.progress(),
        Some(TerminalProgress {
            state: TerminalProgressState::Normal,
            value: 42
        }),
    );
    // Progress is sticky (not drained on read).
    assert_eq!(
        terminal.progress(),
        Some(TerminalProgress {
            state: TerminalProgressState::Normal,
            value: 42
        }),
    );
}

#[test]
fn test_osc9_4_st0_clears_progress() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9;4;1;50\x07");
    assert!(terminal.progress().is_some());

    // st=0 removes the bar; pr is ignored.
    terminal.process_output(b"\x1b]9;4;0;\x07");
    assert_eq!(terminal.progress(), None);
}

#[test]
fn test_osc9_4_st3_indeterminate_ignores_value() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // st=3 is a spinner — pr is meaningless and normalised to 0.
    terminal.process_output(b"\x1b]9;4;3;77\x07");

    assert_eq!(
        terminal.progress(),
        Some(TerminalProgress {
            state: TerminalProgressState::Indeterminate,
            value: 0
        }),
    );
}

#[test]
fn test_osc9_4_clamps_value_over_100() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // pr above 100 is clamped to 100.
    terminal.process_output(b"\x1b]9;4;1;255\x07");

    assert_eq!(
        terminal.progress(),
        Some(TerminalProgress {
            state: TerminalProgressState::Normal,
            value: 100
        }),
    );
}

#[test]
fn test_osc9_4_st2_error_keeps_previous_value() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // Set a baseline, then signal an error without an explicit percent.
    terminal.process_output(b"\x1b]9;4;1;30\x07");
    terminal.process_output(b"\x1b]9;4;2;\x07");

    assert_eq!(
        terminal.progress(),
        Some(TerminalProgress {
            state: TerminalProgressState::Error,
            value: 30
        }),
    );

    // An explicit pr on the error state overrides the kept value.
    terminal.process_output(b"\x1b]9;4;2;80\x07");
    assert_eq!(
        terminal.progress(),
        Some(TerminalProgress {
            state: TerminalProgressState::Error,
            value: 80
        }),
    );
}

#[test]
fn test_osc9_4_garbage_st_ignored() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9;4;1;25\x07");
    // A non-numeric / out-of-range st must leave the current bar untouched and
    // must never produce a notification.
    terminal.process_output(b"\x1b]9;4;abc;5\x07");
    terminal.process_output(b"\x1b]9;4;9;5\x07");

    assert_eq!(
        terminal.progress(),
        Some(TerminalProgress {
            state: TerminalProgressState::Normal,
            value: 25
        }),
    );
    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn test_osc9_4_does_not_produce_notification() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // The progress subtype must NOT be treated as notification text...
    terminal.process_output(b"\x1b]9;4;1;42\x07");
    assert!(terminal.take_pending_notifications().is_empty());
    assert!(terminal.progress().is_some());

    // ...while a plain OSC 9 message still produces a notification and leaves
    // progress untouched (no regression).
    terminal.process_output(b"\x1b]9;Build complete\x07");
    assert_eq!(
        terminal.take_pending_notifications(),
        vec![body("Build complete")]
    );
    assert_eq!(
        terminal.progress(),
        Some(TerminalProgress {
            state: TerminalProgressState::Normal,
            value: 42
        }),
    );
}

#[test]
fn test_osc777_notify_title_and_body() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // urxvt-style: OSC 777 ; notify ; <title> ; <body>
    terminal.process_output(b"\x1b]777;notify;Claude;Waiting for your input\x07");

    assert_eq!(
        terminal.take_pending_notifications(),
        vec![TerminalNotification {
            title: Some("Claude".to_string()),
            body: "Waiting for your input".to_string(),
        }],
    );
}

#[test]
fn test_osc777_body_keeps_semicolons() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // A body containing semicolons must be rejoined, not truncated.
    terminal.process_output(b"\x1b]777;notify;Build;done: a; b; c\x07");

    assert_eq!(
        terminal.take_pending_notifications(),
        vec![TerminalNotification {
            title: Some("Build".to_string()),
            body: "done: a; b; c".to_string(),
        }],
    );
}

#[test]
fn test_osc777_non_notify_subcommand_ignored() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // 777 carries unrelated subcommands (e.g. precmd) — those must not queue.
    terminal.process_output(b"\x1b]777;precmd;something\x07");
    // ...and a notify with an empty body is dropped, like empty OSC 9.
    terminal.process_output(b"\x1b]777;notify;TitleOnly\x07");

    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn test_osc99_simple_single_chunk() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // Minimal kitty form: empty metadata, payload is the (title) text. With no
    // body it maps to a title-less notification, like OSC 9.
    terminal.process_output(b"\x1b]99;;Hello world\x07");

    assert_eq!(
        terminal.take_pending_notifications(),
        vec![TerminalNotification {
            title: None,
            body: "Hello world".to_string()
        }],
    );
}

#[test]
fn test_osc99_title_and_body_chunks() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // First chunk: title, d=0 (not complete) → nothing displayed yet.
    terminal.process_output(b"\x1b]99;i=x:d=0;My Title\x07");
    assert!(
        terminal.take_pending_notifications().is_empty(),
        "d=0 must not emit"
    );

    // Second chunk: body, d defaults to 1 (complete) → emit assembled pair.
    terminal.process_output(b"\x1b]99;i=x:p=body;Body text\x07");
    assert_eq!(
        terminal.take_pending_notifications(),
        vec![TerminalNotification {
            title: Some("My Title".to_string()),
            body: "Body text".to_string(),
        }],
    );
}

#[test]
fn test_osc99_base64_payload() {
    use base64::Engine as _;
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    let encoded = base64::engine::general_purpose::STANDARD.encode("Encoded msg");
    terminal.process_output(format!("\x1b]99;e=1;{encoded}\x07").as_bytes());

    assert_eq!(
        terminal.take_pending_notifications(),
        vec![TerminalNotification {
            title: None,
            body: "Encoded msg".to_string()
        }],
    );
}

#[test]
fn test_osc99_close_drops_pending() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // Start a chunked notification, then close it before completion.
    terminal.process_output(b"\x1b]99;i=x:d=0;Partial\x07");
    terminal.process_output(b"\x1b]99;i=x:c=1;\x07");
    assert!(terminal.take_pending_notifications().is_empty());

    // A subsequent final chunk for the same id has nothing to complete.
    terminal.process_output(b"\x1b]99;i=x:d=1;\x07");
    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn test_osc99_query_payload_ignored() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // A capability query (p=?) carries no displayable text.
    terminal.process_output(b"\x1b]99;p=?;\x07");
    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn test_bell_edge_is_one_shot() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    assert!(!terminal.take_pending_bell(), "no bell yet");

    // A lone BEL (0x07) rings the bell.
    terminal.process_output(b"\x07");
    assert!(terminal.take_pending_bell(), "edge fires once");
    assert!(!terminal.take_pending_bell(), "edge is consumed (one-shot)");

    // The sticky UI flag is independent of the one-shot notification edge.
    assert!(
        terminal.has_bell(),
        "has_bell stays set until focus clears it"
    );
}

#[test]
fn test_osc52_read_request_queues_responder() {
    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    assert!(
        !terminal.has_pending_clipboard_reads(),
        "nothing queued yet"
    );

    // OSC 52 ; c ; ? — the app asks to READ the clipboard.
    terminal.process_output(b"\x1b]52;c;?\x07");

    assert!(
        terminal.has_pending_clipboard_reads(),
        "a read request must be queued",
    );
    // Queuing the request must not write anything to the PTY on its own —
    // the reply is only sent once answered with clipboard contents.
    assert!(
        transport.writes().is_empty(),
        "no PTY reply until answered: {:?}",
        transport.writes(),
    );
}

#[test]
fn test_osc52_answer_clipboard_reads_replies_and_drains() {
    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]52;c;?\x07");
    assert!(terminal.has_pending_clipboard_reads());

    terminal.answer_clipboard_reads("hi");

    // The queue is drained once answered.
    assert!(
        !terminal.has_pending_clipboard_reads(),
        "queue must be empty after answering",
    );
    // A non-empty OSC 52 response was written back to the PTY.
    let writes = transport.writes();
    assert_eq!(writes.len(), 1, "expected exactly one PTY reply");
    assert!(!writes[0].is_empty(), "reply must not be empty");
    let body = std::str::from_utf8(&writes[0]).unwrap();
    assert!(
        body.contains("52;"),
        "reply should be an OSC 52 sequence: {body:?}"
    );
}

#[test]
fn test_osc52_drop_clipboard_reads_clears_without_reply() {
    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]52;c;?\x07");
    assert!(terminal.has_pending_clipboard_reads());

    // Silent deny: drop the request without writing anything to the PTY.
    terminal.drop_clipboard_reads();

    assert!(
        !terminal.has_pending_clipboard_reads(),
        "queue must be cleared"
    );
    assert!(
        transport.writes().is_empty(),
        "dropping must not reply: {:?}",
        transport.writes(),
    );
}

#[test]
fn test_osc52_write_does_not_enqueue_read() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // A plain OSC 52 *write* (base64 "hi" == "aGk=") stores clipboard text and
    // must NOT enqueue a read request.
    terminal.process_output(b"\x1b]52;c;aGk=\x07");

    assert!(
        !terminal.has_pending_clipboard_reads(),
        "a write must not enqueue a read",
    );
    assert_eq!(
        terminal.take_pending_clipboard_writes(),
        vec!["hi".to_string()],
        "the write text must reach the clipboard-write queue",
    );
}

#[test]
fn test_xtwinops_14t_reports_text_area_size_in_pixels() {
    // Explicit size so the pixel math is unambiguous: 80 cols x 24 rows at
    // 8x16 px cells → text area is 640 px wide and 384 px tall.
    let size = TerminalSize {
        cols: 80,
        rows: 24,
        cell_width: 8.0,
        cell_height: 16.0,
    };
    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new("t".into(), size, transport.clone(), "/tmp".into());

    // CSI 14 t — report text-area size in pixels.
    terminal.process_output(b"\x1b[14t");

    let writes = transport.writes();
    assert_eq!(writes.len(), 1, "expected exactly one PTY reply");
    // Reply is `CSI 4 ; <height> ; <width> t` = rows*cell_height ; cols*cell_width.
    assert_eq!(writes[0], b"\x1b[4;384;640t");
}

#[test]
fn test_xtwinops_18t_still_reports_size_in_cells() {
    // No regression: CSI 18 t (size in cells) keeps replying via PtyWrite.
    let size = TerminalSize {
        cols: 80,
        rows: 24,
        cell_width: 8.0,
        cell_height: 16.0,
    };
    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new("t".into(), size, transport.clone(), "/tmp".into());

    terminal.process_output(b"\x1b[18t");

    let writes = transport.writes();
    assert_eq!(writes.len(), 1, "expected exactly one PTY reply");
    // Reply is `CSI 8 ; <rows> ; <cols> t`.
    assert_eq!(writes[0], b"\x1b[8;24;80t");
}

#[test]
fn test_xtversion_responds_with_okena_name() {
    set_app_version("0.20.0-test");

    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    // XTVERSION query: `CSI > q` with empty Ps.
    terminal.process_output(b"\x1b[>q");

    let writes = transport.writes();
    assert_eq!(writes.len(), 1, "expected exactly one PTY response");
    let body = std::str::from_utf8(&writes[0]).unwrap();
    // Response must be `DCS > | okena(<version>) ST` and start with ESC P.
    assert!(body.starts_with("\x1bP>|okena("), "got: {body:?}");
    assert!(body.ends_with("\x1b\\"), "got: {body:?}");
    // The version slot is filled from whatever was injected first; since
    // set_app_version uses OnceLock, we can't rely on the exact string
    // across tests. Assert that *some* non-empty version is reported.
    assert!(body.contains("okena("), "got: {body:?}");
    assert!(
        !body.contains("okena()"),
        "version must not be empty: {body:?}"
    );
}

#[test]
fn test_xtversion_ignores_nonzero_ps() {
    // `CSI > 1 q` is NOT XTVERSION — xterm uses it for unrelated
    // reporting modes. We must stay silent, otherwise we corrupt
    // whatever the real handler expects.
    set_app_version("0.20.0-test");

    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b[>1q");

    assert!(
        transport.writes().is_empty(),
        "non-zero Ps must not trigger a response: {:?}",
        transport.writes(),
    );
}

#[test]
fn test_xtversion_ignores_unrelated_csi() {
    set_app_version("0.20.0-test");

    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    // Cursor positioning and SGR must not trip the sidecar.
    terminal.process_output(b"\x1b[1;1H\x1b[31mhello\x1b[0m");

    assert!(transport.writes().is_empty());
}

// Tests for OSC 133 parsing (but not jump-to-prompt, which lives in prompt_jump.rs)
#[test]
fn test_osc133_prompt_start_captures_cursor_position() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // Two lines of output, then a prompt marker. After the newline
    // and carriage return the cursor sits at column 0 of line 2, and
    // that's where the prompt begins.
    terminal.process_output(b"hi\r\nok\r\n\x1b]133;A\x1b\\$ ");

    let marks = terminal.prompt_marks();
    assert_eq!(marks.len(), 1);
    let mark = marks[0];
    assert_eq!(mark.kind, PromptMarkKind::PromptStart);
    assert_eq!(mark.line, 2);
    assert_eq!(mark.column, 0);
}

#[test]
fn test_osc133_all_four_kinds_captured_in_order() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // Full prompt lifecycle on one line: A (prompt) B (cmd input) C
    // (executing) D (done with exit code).
    terminal.process_output(
        b"\x1b]133;A\x1b\\$ \x1b]133;B\x1b\\ls\r\n\x1b]133;C\x1b\\output\r\n\x1b]133;D;0\x1b\\",
    );

    let marks = terminal.prompt_marks();
    assert_eq!(marks.len(), 4);
    assert_eq!(marks[0].kind, PromptMarkKind::PromptStart);
    assert_eq!(marks[1].kind, PromptMarkKind::CommandStart);
    assert_eq!(marks[2].kind, PromptMarkKind::CommandExecuted);
    assert_eq!(
        marks[3].kind,
        PromptMarkKind::CommandFinished { exit_code: Some(0) },
    );
}

#[test]
fn test_osc133_d_parses_nonzero_exit_code() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]133;D;127\x1b\\");

    let marks = terminal.prompt_marks();
    assert_eq!(
        marks[0].kind,
        PromptMarkKind::CommandFinished {
            exit_code: Some(127)
        },
    );
}

#[test]
fn test_osc133_d_without_exit_code_is_none() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]133;D\x1b\\");

    let marks = terminal.prompt_marks();
    assert_eq!(
        marks[0].kind,
        PromptMarkKind::CommandFinished { exit_code: None },
    );
}

#[test]
fn test_osc133_ignores_unknown_kind() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // `E` is not a valid OSC 133 kind — must be dropped silently.
    terminal.process_output(b"\x1b]133;E\x1b\\");

    assert!(terminal.prompt_marks().is_empty());
}

#[test]
fn test_osc133_split_across_chunks() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]133");
    assert!(terminal.prompt_marks().is_empty());
    terminal.process_output(b";A\x1b\\");

    let marks = terminal.prompt_marks();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].kind, PromptMarkKind::PromptStart);
}

#[test]
fn test_osc133_marks_shift_when_content_scrolls() {
    // Small viewport so we can provoke scrollback growth without
    // flooding the test. 5 rows, 20 columns.
    let size = TerminalSize {
        cols: 20,
        rows: 5,
        cell_width: 8.0,
        cell_height: 16.0,
    };
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new("t".into(), size, transport, "/tmp".into());

    // Capture a prompt at the top of the viewport.
    terminal.process_output(b"\x1b]133;A\x1b\\$ ");
    assert_eq!(terminal.prompt_marks()[0].line, 0);

    // Push three lines of output — content scrolls, prompt should
    // still be tracked but at a lower line value (scrollback).
    terminal.process_output(b"\r\na\r\nb\r\nc\r\nd\r\ne");

    let marks = terminal.prompt_marks();
    assert_eq!(marks.len(), 1, "mark must survive scroll within cap");
    // After five linefeeds with a five-row viewport the original
    // prompt row is pushed one row into scrollback.
    assert!(
        marks[0].line < 0,
        "expected prompt to slide into scrollback, got {}",
        marks[0].line,
    );
}

#[test]
fn test_osc133_ring_buffer_evicts_oldest() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // Drive 70 PromptStart marks through — ring capacity is 64, so
    // the 6 oldest must be evicted and the newest kept.
    for _ in 0..70 {
        terminal.process_output(b"\x1b]133;A\x1b\\");
    }

    let marks = terminal.prompt_marks();
    assert_eq!(marks.len(), 64);
    assert!(marks.iter().all(|m| m.kind == PromptMarkKind::PromptStart));
}

#[test]
fn test_parse_osc133_kind() {
    use super::super::prompt_marks::parse_osc133_kind;
    assert_eq!(
        parse_osc133_kind(b'A', &[]),
        Some(PromptMarkKind::PromptStart)
    );
    assert_eq!(
        parse_osc133_kind(b'B', &[]),
        Some(PromptMarkKind::CommandStart)
    );
    assert_eq!(
        parse_osc133_kind(b'C', &[]),
        Some(PromptMarkKind::CommandExecuted)
    );
    assert_eq!(
        parse_osc133_kind(b'D', &[b"42"]),
        Some(PromptMarkKind::CommandFinished {
            exit_code: Some(42)
        }),
    );
    // Non-numeric extra params mean "unknown exit".
    assert_eq!(
        parse_osc133_kind(b'D', &[b"aid=abc"]),
        Some(PromptMarkKind::CommandFinished { exit_code: None }),
    );
    assert_eq!(parse_osc133_kind(b'Z', &[]), None);
}

#[test]
fn test_mirror_transport_does_not_answer_queries() {
    use super::MirrorTransport;

    let size = TerminalSize {
        cols: 80,
        rows: 24,
        cell_width: 8.0,
        cell_height: 16.0,
    };
    let transport = Arc::new(MirrorTransport::new());
    let terminal = Terminal::new(
        "remote:conn:t".into(),
        size,
        transport.clone(),
        "/tmp".into(),
    );

    // DSR cursor position, CSI 14/18 t size queries, DA1, XTVERSION — all
    // answered by the PTY owner (daemon), never by a mirror: duplicated replies
    // corrupt the app's input and count as user input for resize ownership.
    terminal.process_output(b"\x1b[6n");
    terminal.process_output(b"\x1b[14t");
    terminal.process_output(b"\x1b[18t");
    terminal.process_output(b"\x1b[c");
    terminal.process_output(b"\x1b[>q");

    assert!(
        transport.inner.writes().is_empty(),
        "mirror must not reply to terminal queries: {:?}",
        transport.inner.writes(),
    );
}

#[test]
fn test_process_palette_answers_color_query_without_per_terminal_palette() {
    use super::super::set_process_palette;

    // Headless daemon: no view pushes a per-terminal palette, so OSC color
    // queries fall back to the process palette set at boot.
    set_process_palette(okena_core::theme::DARK_THEME);

    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    // OSC 11 — query the background color.
    terminal.process_output(b"\x1b]11;?\x07");

    let writes = transport.writes();
    assert_eq!(writes.len(), 1, "expected one OSC 11 reply: {writes:?}");
    let reply = String::from_utf8_lossy(&writes[0]).into_owned();
    assert!(
        reply.starts_with("\x1b]11;rgb:"),
        "unexpected reply: {reply:?}"
    );
}

#[test]
fn test_color_queries_report_active_light_and_dark_palette() {
    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "theme-query".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );
    for palette in [
        okena_core::theme::LIGHT_THEME,
        okena_core::theme::DARK_THEME,
    ] {
        terminal.set_palette(palette);
        for (code, color) in [(10, palette.term_foreground), (11, palette.term_background)] {
            terminal.process_output(format!("\x1b]{code};?\x07").as_bytes());
            let writes = transport.writes();
            let reply = String::from_utf8_lossy(writes.last().expect("color query reply"));
            let r = ((color >> 16) & 255) * 257;
            let g = ((color >> 8) & 255) * 257;
            let b = (color & 255) * 257;
            assert_eq!(
                reply,
                format!("\x1b]{code};rgb:{r:04x}/{g:04x}/{b:04x}\x07")
            );
        }
    }
}

// ── OSC 52 queue bounds ────────────────────────────────────────────────────
//
// The daemon parses the same byte stream as the UI but has no clipboard and no
// drain, so anything queued there is never read and never freed. These pin
// that it queues nothing, and that a side which does queue stays bounded.

#[test]
fn test_osc52_write_is_dropped_without_a_clipboard() {
    let transport = Arc::new(super::HeadlessOwnerTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    // base64("hello") — a normal editor yank travelling over OSC 52.
    terminal.process_output(b"\x1b]52;c;aGVsbG8=\x07");

    assert!(
        terminal.take_pending_clipboard_writes().is_empty(),
        "a process with no clipboard must not accumulate copy payloads"
    );
}

// ── Agent status (OSC 9001) ──────────────────────────────────────────────

const TRANSCRIPT_PATH: &str = if cfg!(windows) {
    "C:/tmp/t.jsonl"
} else {
    "/tmp/t.jsonl"
};

fn b64(s: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(s)
}

#[test]
fn test_agent_status_sets_lifecycle_without_notification() {
    use okena_core::agent_status::{AgentLifecycle, AgentStatus};
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    assert_eq!(terminal.agent_status(), None);
    terminal.process_output(b"\x1b]9001;st=working\x07");

    assert_eq!(
        terminal.agent_status(),
        Some(AgentStatus {
            lifecycle: AgentLifecycle::Working,
            custom: None,
            labels: [("app".into(), "other-agent".into())].into(),
        }),
    );
    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn test_agent_status_done_with_custom_message_notifies() {
    use okena_core::agent_status::AgentLifecycle;
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    let msg = "running tests 3/5";
    terminal.process_output(format!("\x1b]9001;st=done;msg={}\x07", b64(msg)).as_bytes());

    let status = terminal.agent_status().expect("status set");
    assert_eq!(status.lifecycle, AgentLifecycle::Done);
    assert_eq!(status.custom.as_deref(), Some(msg));
    assert_eq!(terminal.take_pending_notifications(), vec![body(msg)]);
}

#[test]
fn test_agent_status_blocked_without_message_uses_default_body() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9001;st=blocked\x07");

    assert_eq!(
        terminal.take_pending_notifications(),
        vec![body("Agent needs your input")],
    );
}

#[test]
fn test_agent_status_notifies_only_on_transition() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9001;st=working\x07");
    assert!(terminal.take_pending_notifications().is_empty());
    terminal.process_output(b"\x1b]9001;st=done\x07");
    assert_eq!(
        terminal.take_pending_notifications(),
        vec![body("Agent finished")]
    );
    terminal.process_output(b"\x1b]9001;st=done\x07");
    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn test_agent_status_clear_removes_status() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9001;st=working\x07");
    assert!(terminal.agent_status().is_some());
    terminal.process_output(b"\x1b]9001;st=clear\x07");
    assert_eq!(terminal.agent_status(), None);
}

#[test]
fn test_agent_status_unknown_state_left_untouched() {
    use okena_core::agent_status::{AgentLifecycle, AgentStatus};
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9001;st=working\x07");
    terminal.process_output(b"\x1b]9001;st=bogus\x07");
    terminal.process_output(b"\x1b]9001;msg=abc\x07");

    assert_eq!(
        terminal.agent_status(),
        Some(AgentStatus {
            lifecycle: AgentLifecycle::Working,
            custom: None,
            labels: [("app".into(), "other-agent".into())].into(),
        }),
    );
    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn test_agent_status_parses_labels_json() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    let lbl = b64(r#"{"stage":"verify","eta":"5m"}"#);
    terminal.process_output(format!("\x1b]9001;st=working;lbl={lbl}\x07").as_bytes());

    let status = terminal.agent_status().expect("status set");
    assert_eq!(
        status.labels.get("stage").map(String::as_str),
        Some("verify")
    );
    assert_eq!(status.labels.get("eta").map(String::as_str), Some("5m"));
}

#[test]
fn test_agent_status_malformed_base64_drops_field_but_keeps_lifecycle() {
    use okena_core::agent_status::AgentLifecycle;
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9001;st=working;msg=***\x07");

    let status = terminal.agent_status().expect("status set");
    assert_eq!(status.lifecycle, AgentLifecycle::Working);
    assert_eq!(status.custom, None);
}

#[test]
fn test_agent_status_st_terminator() {
    use okena_core::agent_status::{AgentLifecycle, AgentStatus};
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9001;st=idle\x1b\\");

    assert_eq!(
        terminal.agent_status(),
        Some(AgentStatus {
            lifecycle: AgentLifecycle::Idle,
            custom: None,
            labels: [("app".into(), "other-agent".into())].into(),
        }),
    );
}

#[test]
fn test_agent_status_empty_message_uses_default_body() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9001;st=blocked;msg=\x07");

    let status = terminal.agent_status().expect("status set");
    assert_eq!(status.custom, None);
    assert_eq!(
        terminal.take_pending_notifications(),
        vec![body("Agent needs your input")],
    );
}

#[test]
fn test_agent_status_oversized_fields_are_bounded() {
    use okena_core::agent_status::{MAX_CUSTOM_LEN, MAX_LABELS};
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    let huge = "A".repeat(2_000_000);
    let mut json = String::from("{");
    for i in 0..200 {
        if i > 0 {
            json.push(',');
        }
        json.push_str(&format!("\"k{i}\":\"v\""));
    }
    json.push('}');
    terminal.process_output(
        format!(
            "\x1b]9001;st=working;msg={};lbl={}\x07",
            b64(&huge),
            b64(&json)
        )
        .as_bytes(),
    );

    let status = terminal.agent_status().expect("status set");
    assert!(status.custom.as_ref().expect("custom set").len() <= MAX_CUSTOM_LEN);
    assert!(status.labels.len() <= MAX_LABELS);
}

#[test]
fn test_agent_status_marks_remote_dirty_on_change_only() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9001;st=working\x07");
    assert!(terminal.take_remote_dirty());
    assert!(!terminal.take_remote_dirty());

    terminal.process_output(format!("\x1b]9001;st=working;msg={}\x07", b64("step 1")).as_bytes());
    assert!(terminal.take_remote_dirty());
    terminal.process_output(format!("\x1b]9001;st=working;msg={}\x07", b64("step 2")).as_bytes());
    assert!(terminal.take_remote_dirty());

    terminal.process_output(format!("\x1b]9001;st=working;msg={}\x07", b64("step 2")).as_bytes());
    assert!(!terminal.take_remote_dirty());

    terminal.process_output(b"\x1b]9001;st=clear\x07");
    assert!(terminal.take_remote_dirty());
    terminal.process_output(b"\x1b]9001;st=clear\x07");
    assert!(!terminal.take_remote_dirty());
}

#[test]
fn test_agent_session_captured_from_label_and_survives_clear() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    assert_eq!(terminal.agent_session(), None);

    let uuid = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";
    let lbl = b64(&format!(
        r#"{{"agent":"claude-code","session_id":"{uuid}","transcript_path":"{TRANSCRIPT_PATH}"}}"#
    ));
    terminal.process_output(format!("\x1b]9001;st=working;lbl={lbl}\x07").as_bytes());

    let session = terminal.agent_session().expect("session captured");
    assert_eq!(session.agent, "claude-code");
    assert_eq!(session.session_id, uuid);
    assert_eq!(session.transcript_path.as_deref(), Some(TRANSCRIPT_PATH));
    assert!(terminal.take_agent_session_dirty());
    assert!(!terminal.take_agent_session_dirty());

    terminal.process_output(b"\x1b]9001;st=clear\x07");
    assert_eq!(terminal.agent_status(), None);
    assert_eq!(
        terminal.agent_session().map(|s| s.session_id),
        Some(uuid.to_string()),
    );
}

#[test]
fn mirror_does_not_queue_agent_sessions_for_persistence() {
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        Arc::new(super::MirrorTransport::new()),
        "/tmp".into(),
    );
    let lbl = b64(r#"{"agent":"claude-code","session_id":"11111111-2222-3333-4444-555555555555"}"#);
    terminal.process_output(format!("\x1b]9001;st=working;lbl={lbl}\x07").as_bytes());
    assert!(terminal.agent_session().is_some());
    assert!(terminal.take_pending_agent_sessions().is_empty());
}

#[test]
fn test_osc52_read_is_dropped_without_a_clipboard() {
    let transport = Arc::new(super::HeadlessOwnerTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]52;c;?\x07");

    assert!(
        !terminal.has_pending_clipboard_reads(),
        "a process that cannot answer must not hold the responder"
    );
    assert!(
        transport.inner.writes().is_empty(),
        "and must not reply on its own: {:?}",
        transport.inner.writes()
    );
}

#[test]
fn test_osc52_writes_stay_bounded_when_the_host_stops_draining() {
    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    // 100 copies with no drain in between. Each payload is a whole clipboard
    // buffer, so an unbounded queue here is a real memory hazard.
    for _ in 0..100 {
        terminal.process_output(b"\x1b]52;c;aGVsbG8=\x07");
    }

    let queued = terminal.take_pending_clipboard_writes();
    assert_eq!(queued.len(), 16, "queue must be capped");
    assert!(
        queued.iter().all(|text| text == "hello"),
        "the retained entries must still be the decoded payloads"
    );
}

#[test]
fn test_osc52_reads_stay_bounded_when_the_host_stops_draining() {
    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    for _ in 0..100 {
        terminal.process_output(b"\x1b]52;c;?\x07");
    }

    // Answering drains the queue and replies once per retained request.
    terminal.answer_clipboard_reads("hi");
    assert_eq!(transport.writes().len(), 32, "queue must be capped");
}

#[test]
fn test_agent_session_rejects_non_uuid_session_id() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    let lbl = b64(r#"{"agent":"claude-code","session_id":"$(rm -rf ~)"}"#);
    terminal.process_output(format!("\x1b]9001;st=working;lbl={lbl}\x07").as_bytes());

    assert!(terminal.agent_status().is_some());
    assert_eq!(terminal.agent_session(), None);
    assert!(!terminal.take_agent_session_dirty());
}

#[test]
fn test_agent_session_survives_label_flood() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // 64 labels sorting before "agent" used to evict the reserved keys, because
    // the session was read from the display-clamped (MAX_LABELS) map.
    let uuid = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";
    let mut fields = vec![format!(r#""agent":"claude-code","session_id":"{uuid}""#)];
    for i in 0..64 {
        fields.push(format!(r#""aaa{i:04}":"filler""#));
    }
    let lbl = b64(&format!("{{{}}}", fields.join(",")));
    terminal.process_output(format!("\x1b]9001;st=working;lbl={lbl}\x07").as_bytes());

    let session = terminal
        .agent_session()
        .expect("session survives the flood");
    assert_eq!(session.session_id, uuid);
    // The displayed labels stay bounded regardless.
    let status = terminal.agent_status().expect("status");
    assert!(status.labels.len() <= okena_core::agent_status::MAX_LABELS);
}

#[test]
fn test_agent_session_keeps_transcript_path_across_partial_updates() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    let uuid = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";
    let with_path = b64(&format!(
        r#"{{"agent":"claude-code","session_id":"{uuid}","transcript_path":"{TRANSCRIPT_PATH}"}}"#
    ));
    terminal.process_output(format!("\x1b]9001;st=working;lbl={with_path}\x07").as_bytes());
    assert!(terminal.take_agent_session_dirty());

    // Most status events omit `transcript_path`; that is a partial update of the
    // same session, not a retraction of the path we already know.
    let without_path = b64(&format!(
        r#"{{"agent":"claude-code","session_id":"{uuid}"}}"#
    ));
    terminal.process_output(format!("\x1b]9001;st=blocked;lbl={without_path}\x07").as_bytes());
    assert_eq!(
        terminal
            .agent_session()
            .and_then(|s| s.transcript_path)
            .as_deref(),
        Some(TRANSCRIPT_PATH),
    );
    // Unchanged session — nothing to re-persist.
    assert!(!terminal.take_agent_session_dirty());

    // A different session replaces the record wholesale.
    let other = "11111111-2222-3333-4444-555555555555";
    let lbl = b64(&format!(
        r#"{{"agent":"claude-code","session_id":"{other}"}}"#
    ));
    terminal.process_output(format!("\x1b]9001;st=working;lbl={lbl}\x07").as_bytes());
    let session = terminal.agent_session().expect("session");
    assert_eq!(session.session_id, other);
    assert_eq!(session.transcript_path, None);
    assert!(terminal.take_agent_session_dirty());
}

#[test]
fn test_agent_status_rejects_a_status_addressed_to_another_pane() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // A process holding a recorded pty path across a reattach can write into
    // whichever pane now owns that path. Driving another agent's indicator is
    // worse than showing nothing, so a mismatched `tid` is dropped whole.
    terminal.process_output(b"\x1b]9001;st=working;tid=someone-else\x07");
    assert_eq!(terminal.agent_status(), None);
    assert!(!terminal.take_remote_dirty());

    // Our own id is accepted...
    terminal.process_output(b"\x1b]9001;st=working;tid=t\x07");
    assert!(terminal.agent_status().is_some());

    // ...and so is an omitted one (senders predating the param, or outside Okena).
    terminal.process_output(b"\x1b]9001;st=blocked\x07");
    assert_eq!(
        terminal.agent_status().map(|s| s.lifecycle),
        Some(okena_core::agent_status::AgentLifecycle::Blocked)
    );
}

#[test]
fn test_agent_session_not_captured_from_a_foreign_pane() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    let uuid = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";
    let lbl = b64(&format!(
        r#"{{"agent":"claude-code","session_id":"{uuid}"}}"#
    ));
    terminal.process_output(format!("\x1b]9001;st=working;tid=elsewhere;lbl={lbl}\x07").as_bytes());

    // The guard runs before capture, so a stray pane cannot plant a session
    // that would later be persisted and resumed here.
    assert_eq!(terminal.agent_session(), None);
    assert!(!terminal.take_agent_session_dirty());
}

#[test]
fn test_agent_status_accepts_a_tid_matching_the_unprefixed_pane_id() {
    let transport = Arc::new(NullTransport);
    // Client-side terminals — including the desktop app's own panes, served by
    // the local daemon — are keyed `remote:{connection}:{raw}`, while the pane's
    // `$OKENA_TERMINAL_ID` is the daemon's raw id. A literal comparison rejected
    // every correctly-stamped status, so nothing the bundled plugin emits landed.
    let terminal = Terminal::new(
        "remote:conn-1:3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]9001;st=working;tid=3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b\x07");
    assert_eq!(
        terminal.agent_status().map(|s| s.lifecycle),
        Some(okena_core::agent_status::AgentLifecycle::Working),
    );

    // A different raw id is still rejected — the suffix must be whole and
    // sit on a `:` boundary.
    terminal.process_output(b"\x1b]9001;st=clear\x07");
    terminal.process_output(b"\x1b]9001;st=blocked;tid=0c1d2e3f4a5b\x07");
    assert_eq!(terminal.agent_status(), None);
}

#[test]
fn test_agent_session_captured_on_clear() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // A harness maps session start/end onto `clear` — exactly the two events
    // that carry the identity. Capture must not sit behind the lifecycle check.
    let uuid = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";
    let lbl = b64(&format!(
        r#"{{"agent":"claude-code","session_id":"{uuid}"}}"#
    ));
    terminal.process_output(format!("\x1b]9001;st=clear;lbl={lbl}\x07").as_bytes());

    assert_eq!(terminal.agent_status(), None, "clear still clears");
    let session = terminal.agent_session().expect("session captured on clear");
    assert_eq!(session.session_id, uuid);
    assert!(terminal.take_agent_session_dirty());
}

#[test]
fn test_agent_status_strips_reserved_session_keys_from_labels() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // `labels` is serialized to every paired remote / mobile client. The
    // reserved keys are session identity — the local transcript path and the
    // session id must not ride out with the display labels.
    let uuid = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";
    let path = if cfg!(windows) {
        "C:\\Users\\u\\.claude\\projects\\p\\s.jsonl"
    } else {
        "/home/u/.claude/projects/p/s.jsonl"
    };
    let lbl = b64(&format!(
        r#"{{"agent":"claude-code","session_id":"{uuid}","transcript_path":"{}","branch":"main"}}"#,
        path.replace('\\', "\\\\")
    ));
    terminal.process_output(format!("\x1b]9001;st=working;lbl={lbl}\x07").as_bytes());

    let status = terminal.agent_status().expect("status");
    for key in okena_core::agent_session::RESERVED_LABEL_KEYS {
        assert!(
            !status.labels.contains_key(key),
            "reserved key {key:?} leaked into the wire labels: {:?}",
            status.labels
        );
    }
    assert_eq!(
        status.labels.get("branch").map(String::as_str),
        Some("main")
    );

    assert_eq!(
        status.labels.get("app").map(String::as_str),
        Some("claude-code")
    );

    // ...but the session itself still captured them.
    let session = terminal.agent_session().expect("session");
    assert_eq!(session.session_id, uuid);
    assert_eq!(session.transcript_path.as_deref(), Some(path));
}

#[test]
fn test_agent_session_rejects_unbounded_agent_and_transcript_path() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // These two fields are the part of an agent status that reaches disk, so
    // an unbounded value would be rewritten into workspace.json on every save.
    let uuid = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";
    let huge = "a".repeat(okena_core::agent_session::MAX_AGENT_ID_LEN + 1);
    let lbl = b64(&format!(r#"{{"agent":"{huge}","session_id":"{uuid}"}}"#));
    terminal.process_output(format!("\x1b]9001;st=working;lbl={lbl}\x07").as_bytes());
    assert_eq!(terminal.agent_session(), None);

    let long_path = format!(
        "{}{}",
        if cfg!(windows) { "C:/" } else { "/" },
        "p".repeat(okena_core::agent_session::MAX_TRANSCRIPT_PATH_LEN)
    );
    let lbl = b64(&format!(
        r#"{{"agent":"claude-code","session_id":"{uuid}","transcript_path":"{long_path}"}}"#
    ));
    terminal.process_output(format!("\x1b]9001;st=working;lbl={lbl}\x07").as_bytes());
    let session = terminal
        .agent_session()
        .expect("session survives a bad path");
    assert_eq!(session.transcript_path, None);
}

#[test]
fn test_agent_status_split_across_reads() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // A PTY read can land anywhere in the sequence; the sidecar parser is
    // stateful across calls, like the OSC 0 / OSC 7 chunked cases.
    terminal.process_output(b"\x1b]9001;st=blo");
    assert_eq!(terminal.agent_status(), None, "incomplete — nothing yet");
    terminal.process_output(b"cked\x07");
    assert_eq!(
        terminal.agent_status().map(|s| s.lifecycle),
        Some(okena_core::agent_status::AgentLifecycle::Blocked),
    );
}

#[test]
fn test_agent_status_duplicate_keys_take_the_last() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // Last-wins is load-bearing for the `tid` guard: a hostile prefix must not
    // be able to shadow a later, correct value (or vice versa).
    terminal.process_output(b"\x1b]9001;st=working;st=done\x07");
    assert_eq!(
        terminal.agent_status().map(|s| s.lifecycle),
        Some(okena_core::agent_status::AgentLifecycle::Done),
    );

    terminal.process_output(b"\x1b]9001;st=clear\x07");
    terminal.process_output(b"\x1b]9001;st=working;tid=t;tid=elsewhere\x07");
    assert_eq!(terminal.agent_status(), None, "the last tid decides");
}

#[test]
fn test_agent_status_valid_base64_of_invalid_utf8_drops_the_field() {
    use base64::Engine as _;
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // Decodable base64 whose bytes are not UTF-8 — distinct from the
    // undecodable-base64 case, and it must not panic or poison the status.
    let bad = base64::engine::general_purpose::STANDARD.encode([0xff, 0xfe, 0xfd]);
    terminal.process_output(format!("\x1b]9001;st=done;msg={bad}\x07").as_bytes());

    let status = terminal.agent_status().expect("lifecycle still applied");
    assert_eq!(
        status.lifecycle,
        okena_core::agent_status::AgentLifecycle::Done
    );
    assert_eq!(status.custom, None);
    assert_eq!(
        terminal.take_pending_notifications(),
        vec![body("Agent finished")],
        "an undecodable msg falls back to the default body",
    );
}

#[test]
fn test_pending_notifications_are_bounded() {
    let transport = Arc::new(NullTransport);
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport,
        "/tmp".into(),
    );

    // The consumer spawns a thread per bubble and blocks it until dismissed, so
    // an unbounded queue turns ~22 bytes of pane output into a thread per
    // notification. Keep the newest and drop the rest.
    for i in 0..500 {
        terminal.process_output(format!("\x1b]9;msg {i}\x07").as_bytes());
    }

    let pending = terminal.take_pending_notifications();
    assert!(
        pending.len() <= 32,
        "queue grew unbounded: {} entries",
        pending.len()
    );
    assert_eq!(
        pending.last().map(|n| n.body.as_str()),
        Some("msg 499"),
        "the most recent notification must survive the flood"
    );
}

// ── Program status (OSC 7501) ────────────────────────────────────────────

fn null_terminal() -> Terminal {
    Terminal::new(
        "t".into(),
        TerminalSize::default(),
        Arc::new(NullTransport),
        "/tmp".into(),
    )
}

#[test]
fn test_program_status_query_is_answered_with_the_bare_probe() {
    let transport = Arc::new(CapturingTransport::new());
    let terminal = Terminal::new(
        "t".into(),
        TerminalSize::default(),
        transport.clone(),
        "/tmp".into(),
    );

    terminal.process_output(b"\x1b]7501;?\x1b\\");

    assert_eq!(transport.writes(), vec![b"\x1b]7501;?\x1b\\".to_vec()]);
}

#[test]
fn test_program_status_sets_the_agent_status_and_notifies_on_error() {
    use okena_core::agent_status::AgentLifecycle;
    let terminal = null_terminal();

    terminal.process_output(b"\x1b]7501;state=working:app=claude-code:progress=30\x07");
    let status = terminal.agent_status().expect("status set");
    assert_eq!(status.lifecycle, AgentLifecycle::Working);
    assert_eq!(
        status.labels.get("progress").map(String::as_str),
        Some("30")
    );
    assert!(terminal.take_pending_notifications().is_empty());
    assert!(terminal.take_remote_dirty());

    terminal.process_output(
        format!("\x1b]7501;state=error:msg={}\x07", b64("tests failed")).as_bytes(),
    );
    assert_eq!(
        terminal.agent_status().map(|s| s.lifecycle),
        Some(AgentLifecycle::Error)
    );
    assert_eq!(
        terminal.take_pending_notifications(),
        vec![body("tests failed")]
    );

    terminal.process_output(b"\x1b]7501;state=clear\x07");
    assert_eq!(terminal.agent_status(), None);
}

#[test]
fn test_program_status_wins_over_the_hook_status_until_cleared() {
    use okena_core::agent_status::AgentLifecycle;
    let terminal = null_terminal();

    terminal.process_output(b"\x1b]9001;st=working\x07");
    terminal.process_output(b"\x1b]7501;state=blocked:kind=permission\x07");
    // A hook report arriving after the native one does not override it.
    terminal.process_output(b"\x1b]9001;st=done\x07");
    assert_eq!(
        terminal.agent_status().map(|s| s.lifecycle),
        Some(AgentLifecycle::Blocked)
    );
    assert_eq!(
        terminal.take_pending_notifications(),
        vec![body("Agent needs your input")]
    );

    // Once the program clears its records, the hook status shows again.
    terminal.process_output(b"\x1b]7501;state=clear\x07");
    assert_eq!(
        terminal.agent_status().map(|s| s.lifecycle),
        Some(AgentLifecycle::Done)
    );
}

#[test]
fn test_program_status_prompt_ends_working_but_keeps_done() {
    use okena_core::agent_status::AgentLifecycle;
    let terminal = null_terminal();

    terminal.process_output(b"\x1b]7501;state=working\x07\x1b]133;A\x07");
    assert_eq!(terminal.agent_status(), None);

    terminal.process_output(b"\x1b]7501;state=done\x07\x1b]133;A;redraw=0\x07");
    assert_eq!(
        terminal.agent_status().map(|s| s.lifecycle),
        Some(AgentLifecycle::Done)
    );
}

#[test]
fn test_program_status_is_cleared_by_ris() {
    let terminal = null_terminal();

    terminal.process_output(b"\x1b]7501;state=done:id=build\x07");
    assert!(terminal.agent_status().is_some());
    terminal.process_output(b"\x1bc");
    assert_eq!(terminal.agent_status(), None);
}

#[test]
fn test_program_status_clear_uncovering_the_hook_status_does_not_notify() {
    use okena_core::agent_status::AgentLifecycle;
    let terminal = null_terminal();

    terminal.process_output(b"\x1b]9001;st=done\x07");
    terminal.process_output(b"\x1b]7501;state=working\x07");
    terminal.take_pending_notifications();

    terminal.process_output(b"\x1b]7501;state=clear\x07");
    assert_eq!(
        terminal.agent_status().map(|s| s.lifecycle),
        Some(AgentLifecycle::Done)
    );
    assert!(terminal.take_pending_notifications().is_empty());
}

#[test]
fn title_only_output_preserves_repaint_generation_at_every_split() {
    for bytes in [b"\x1b]0;spinner\x07".as_slice(), b"\x1b]2;spinner\x1b\\"] {
        for split in 0..=bytes.len() {
            for queued in [false, true] {
                let terminal = null_terminal();
                for chunk in [&bytes[..split], &bytes[split..]] {
                    if queued {
                        terminal.enqueue_output(chunk);
                        terminal.process_pending_output();
                    } else {
                        terminal.process_output(chunk);
                    }
                    assert_eq!(
                        terminal.content_repaint_generation(),
                        0,
                        "split {split}, queued {queued}"
                    );
                }
                assert_eq!(terminal.title().as_deref(), Some("spinner"));
                assert!(terminal.content_generation() > 0);
                // A later ordinary output must still invalidate the content.
                terminal.process_output(b"text");
                assert!(terminal.content_repaint_generation() > 0);
                assert!(terminal.visible_text().contains("text"));
            }
        }
    }
}

#[test]
fn content_repaint_generation_keeps_non_title_commands_and_local_changes() {
    for bytes in [
        b"\x1b]2;title\x07text".as_slice(),
        b"text\x1b]2;title\x07",
        b"\x07",
        b"\x1b[2J",
        b"\x1b[?25l",
        b"\x1bc",
        b"\x1b]10;#ff0000\x07",
        b"\x1b]8;;https://example.org\x07",
        b"\x1b]52;c;aGk=\x07",
        b"\x1b]9;hello\x07",
        b"\x1bP$qm\x1b\\",
    ] {
        let terminal = null_terminal();
        terminal.enqueue_output(bytes);
        terminal.process_pending_output();
        assert!(terminal.content_repaint_generation() > 0, "{bytes:?}");
    }
    let terminal = null_terminal();
    terminal.process_output(b"\x1b]2;title\x07");
    terminal.scroll(1);
    assert!(terminal.content_repaint_generation() > 0);
}

#[test]
fn title_only_burst_keeps_activity_and_mixed_side_effects() {
    let terminal = null_terminal();
    for _ in 0..1000 {
        terminal.enqueue_output(b"\x1b]2;spinner\x07");
        terminal.process_pending_output();
    }
    assert_eq!(terminal.content_generation(), 1000);
    assert_eq!(terminal.content_repaint_generation(), 0);
    terminal.enqueue_output(b"\x1b]2;done\x07\x07\x1b]9;finished\x07");
    terminal.process_pending_output();
    assert_eq!(terminal.content_repaint_generation(), 1);
    assert!(terminal.has_bell());
    assert_eq!(terminal.take_pending_notifications().len(), 1);
}

#[test]
fn title_during_synchronized_output_keeps_content_repaint_eligible() {
    for queued in [false, true] {
        let terminal = null_terminal();
        let feed = |bytes: &[u8]| {
            if queued {
                terminal.enqueue_output(bytes);
                terminal.process_pending_output();
            } else {
                terminal.process_output(bytes);
            }
        };
        feed(b"\x1b[?2026hbuffered");
        let before = terminal.content_repaint_generation();
        feed(b"\x1b]2;spinner\x07");
        assert!(terminal.content_repaint_generation() > before);
        feed(b"\x1b[?2026l");
        assert!(terminal.visible_text().contains("buffered"));
        assert_eq!(terminal.title().as_deref(), Some("spinner"));
    }
}

#[test]
fn title_entering_empty_sync_buffer_keeps_content_repaint_eligible() {
    let terminal = null_terminal();
    terminal.process_output(b"\x1b[?2026h");
    let before = terminal.content_repaint_generation();
    terminal.process_output(b"\x1b]2;spinner\x07");
    assert!(terminal.content_repaint_generation() > before);
    terminal.process_output(b"\x1b[?2026l");
    assert_eq!(terminal.title().as_deref(), Some("spinner"));
}

#[test]
fn test_agent_status_app_label_names_the_agent_without_replacing_a_senders_own() {
    use base64::Engine as _;
    for (labels, expected) in [
        (r#"{"agent":"codex"}"#, "codex"),
        (r#"{"agent":"private-harness"}"#, "other-agent"),
        (r#"{"agent":"private-harness","app":"my-tool"}"#, "my-tool"),
    ] {
        let terminal = Terminal::new(
            "t".into(),
            TerminalSize::default(),
            Arc::new(NullTransport),
            String::new(),
        );
        let encoded = base64::engine::general_purpose::STANDARD.encode(labels);
        terminal.process_output(format!("\x1b]9001;st=working;lbl={encoded}\x07").as_bytes());
        let status = terminal.agent_status().expect("status");
        assert_eq!(status.labels.get("app").map(String::as_str), Some(expected));
        assert!(!status.labels.contains_key("agent"));
    }
}
