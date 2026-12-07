//! GPUI-free toast forwarder: drains the daemon's [`HookMonitor`] pending toasts
//! and broadcasts them to connected clients as [`ApiToast`]s.
//!
//! ## Why this exists
//!
//! In the in-process GUI, the toast overlay polls `HookMonitor::drain_pending_toasts`
//! every ~50ms and shows the results via `ToastManager`. The daemon runs the
//! lifecycle hooks (so hook failures queue toasts in *its* `HookMonitor`) but has
//! no surface to display them — and the thin-client GUI never sees them because
//! the hooks ran remotely. This loop closes that gap: it periodically drains the
//! daemon's `HookMonitor` and pushes each toast onto the toast broadcast that the
//! remote server fans out over the WebSocket (`WsOutbound::Toast`).
//!
//! ## Draining vs. delivery
//!
//! Draining is unconditional: we drain (and thus clear) the pending queue every
//! cycle even when no client is connected, so the queue can never grow unbounded
//! while the daemon runs unattended. `broadcast::Sender::send` returns
//! `Err(SendError)` when there are no receivers — that is expected and ignored
//! (fire-and-forget, mirroring the git-status broadcast). A toast produced while
//! no client is connected is simply dropped; daemon toasts are non-critical
//! notifications, not durable state.
//!
//! The exception is a toast raised at startup (`startup_toasts`): no client can
//! be connected yet, so the loop holds those until the first one subscribes.

use std::time::Duration;

use okena_core::api::ApiToast;
use okena_hooks::HookMonitor;

/// How often to drain the `HookMonitor` and forward pending toasts. Roughly
/// matches the GUI toast overlay's 50ms poll, but looser since these toasts are
/// non-critical and a small extra latency is unnoticeable.
const TOAST_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Run the daemon toast-forward loop forever (cancelled on daemon shutdown when
/// its `LocalSet`/runtime is torn down).
///
/// Each cycle drains the `HookMonitor`'s pending toasts and broadcasts each one
/// as an [`ApiToast`]; a send with no receivers is ignored. `startup_toasts` go
/// out once a client is subscribed. With no `HookMonitor` (hooks disabled) and
/// nothing held there is nothing to forward, so the loop returns rather than
/// spinning.
pub async fn run_toast_poll(
    hook_monitor: Option<HookMonitor>,
    toast_tx: tokio::sync::broadcast::Sender<ApiToast>,
    state_version: tokio::sync::watch::Sender<u64>,
    mut startup_toasts: Vec<ApiToast>,
) {
    let mut monitor_version = 0;
    loop {
        send_held_once_subscribed(&mut startup_toasts, &toast_tx);
        if let Some(hook_monitor) = hook_monitor.as_ref() {
            for toast in hook_monitor.drain_pending_toasts() {
                // Ignore the no-receivers error: clients may come and go, and
                // these toasts are fire-and-forget. Draining above already
                // cleared the queue so it cannot grow unbounded regardless of
                // delivery.
                let _ = toast_tx.send(toast.to_api());
            }
            let next_version = hook_monitor.version();
            if next_version != monitor_version {
                monitor_version = next_version;
                state_version.send_modify(|version| *version = version.wrapping_add(1));
            }
        } else if startup_toasts.is_empty() {
            return;
        }
        tokio::time::sleep(TOAST_POLL_INTERVAL).await;
    }
}

/// Broadcast `held` and clear it, but only while some client is subscribed:
/// a send without receivers would lose them.
fn send_held_once_subscribed(
    held: &mut Vec<ApiToast>,
    toast_tx: &tokio::sync::broadcast::Sender<ApiToast>,
) {
    if held.is_empty() || toast_tx.receiver_count() == 0 {
        return;
    }
    for toast in held.drain(..) {
        let _ = toast_tx.send(toast);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okena_hooks::HookStatus;

    /// A failed hook queues a toast in the monitor; one drain cycle forwards it
    /// to a subscribed receiver as an `ApiToast` carrying the error level.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forwards_pending_hook_toast_to_receiver() {
        let monitor = HookMonitor::new();
        let id = monitor.record_start("pre_merge", "exit 1", "proj", None);
        monitor.record_finish(
            id,
            HookStatus::Failed {
                duration: Duration::from_millis(1),
                exit_code: 1,
                stderr: "boom".to_string(),
            },
        );

        let (tx, mut rx) = tokio::sync::broadcast::channel::<ApiToast>(8);

        // Manually run a single drain cycle (the public loop sleeps forever).
        for toast in monitor.drain_pending_toasts() {
            let _ = tx.send(toast.to_api());
        }

        let api = rx.try_recv().expect("a toast should have been forwarded");
        assert_eq!(api.level, "error");
        assert!(api.message.contains("pre_merge"));
        // The queue was drained — a second cycle forwards nothing.
        assert!(monitor.drain_pending_toasts().is_empty());
    }

    /// Draining still happens with no receivers: the `send` error is swallowed
    /// and the queue is cleared so it cannot grow unbounded.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn drains_even_without_receivers() {
        let monitor = HookMonitor::new();
        let id = monitor.record_start("on_open", "bad", "proj", None);
        monitor.record_finish(
            id,
            HookStatus::SpawnError {
                message: "not found".to_string(),
            },
        );

        // Sender with no live receiver: `send` errors, but draining proceeds.
        let (tx, _) = tokio::sync::broadcast::channel::<ApiToast>(8);
        for toast in monitor.drain_pending_toasts() {
            let _ = tx.send(toast.to_api());
        }

        assert!(monitor.drain_pending_toasts().is_empty());
    }

    /// A startup toast outlives the window in which no client is connected and
    /// reaches the first one that subscribes, exactly once.
    #[test]
    fn startup_toast_waits_for_the_first_subscriber() {
        let (tx, _) = tokio::sync::broadcast::channel::<ApiToast>(8);
        let mut held = vec![okena_state::Toast::warning("removed").to_api()];

        send_held_once_subscribed(&mut held, &tx);
        assert_eq!(held.len(), 1, "nobody to tell yet, so it is kept");

        let mut rx = tx.subscribe();
        send_held_once_subscribed(&mut held, &tx);
        assert_eq!(rx.try_recv().expect("delivered").message, "removed");
        assert!(held.is_empty());

        let mut late = tx.subscribe();
        send_held_once_subscribed(&mut held, &tx);
        assert!(
            late.try_recv().is_err(),
            "sent once, not to every later client"
        );
    }

    /// No hook monitor → the loop returns immediately (no panic, no spin).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn returns_immediately_without_hook_monitor() {
        let (tx, _) = tokio::sync::broadcast::channel::<ApiToast>(8);
        let (state_tx, _) = tokio::sync::watch::channel(0);
        run_toast_poll(None, tx, state_tx, Vec::new()).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn publishes_hook_start_and_completion_to_state_watchers() {
        let monitor = HookMonitor::new();
        let (toast_tx, _) = tokio::sync::broadcast::channel::<ApiToast>(8);
        let (state_tx, mut state_rx) = tokio::sync::watch::channel(0);
        let task = tokio::spawn(run_toast_poll(
            Some(monitor.clone()),
            toast_tx,
            state_tx,
            Vec::new(),
        ));

        let id = monitor.record_start("on_open", "true", "proj", None);
        tokio::time::timeout(Duration::from_secs(1), state_rx.changed())
            .await
            .expect("hook start should publish")
            .expect("state sender should remain live");

        monitor.record_finish(
            id,
            HookStatus::Succeeded {
                duration: Duration::from_millis(1),
            },
        );
        tokio::time::timeout(Duration::from_secs(1), state_rx.changed())
            .await
            .expect("hook completion should publish")
            .expect("state sender should remain live");

        task.abort();
    }
}
