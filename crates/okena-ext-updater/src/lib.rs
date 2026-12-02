#![cfg_attr(not(test), warn(clippy::unwrap_used, clippy::expect_used))]

pub mod checker;
pub mod daemon_client;
pub mod downloader;
pub mod installer;
mod local_build;
pub mod manager;
mod process;
#[cfg(feature = "gpui-ui")]
mod settings;
mod status;
#[cfg(feature = "gpui-ui")]
mod update_checker;
pub mod whats_new;

#[cfg(feature = "gpui-ui")]
use gpui::AppContext as _;
#[cfg(feature = "gpui-ui")]
use okena_extensions::{ExtensionInstance, ExtensionManifest, ExtensionRegistration};
#[cfg(feature = "gpui-ui")]
use std::sync::Arc;

/// The GitHub repo (`owner/name`) okena's releases are published to. The update
/// check, version history, release links and install scripts all use it.
pub const RELEASE_REPO: &str = "n1rna/okena";

// Re-export public types used by the host app
pub use checker::{ReleaseCatalog, ReleaseNote, ReleaseNotes, RevertRelease};
#[cfg(feature = "gpui-ui")]
pub use installer::restart_app;
#[cfg(feature = "gpui-ui")]
pub use local_build::{GlobalLocalBuild, LocalBuildState, LocalBuildStatus};
pub use local_build::{LocalCheckout, detect_local_checkout};
pub use status::{
    GlobalUpdateInfo, UpdateChannel, UpdateInfo, UpdateReservation, UpdateStatus,
    UpdateStatusSnapshot,
};

#[cfg(feature = "gpui-ui")]
gpui::actions!(
    updater,
    [RebuildLocal, RestartLocalBuild, OpenUpdateSettings]
);

#[cfg(feature = "gpui-ui")]
pub const EXTENSION_ID: &str = "updater";

/// The GitHub tag for a candidate reported by update status.
pub fn update_version_label(version: &str) -> String {
    if version.starts_with("nightly-") {
        version.to_string()
    } else {
        format!("v{version}")
    }
}

#[cfg(feature = "gpui-ui")]
pub fn register() -> ExtensionRegistration {
    ExtensionRegistration {
        manifest: ExtensionManifest {
            id: EXTENSION_ID,
            name: "Auto Update",
            default_enabled: true,
        },
        activate: Arc::new(|app| {
            let widget = app.new(crate::status::UpdateStatusWidget::new);
            ExtensionInstance {
                status_bar_widgets: vec![],
                status_bar_right_widgets: vec![widget.into()],
            }
        }),
        settings_view: Some(Arc::new(|app| {
            gpui::AnyView::from(app.new(crate::settings::UpdaterSettingsView::new))
        })),
    }
}

/// Initialize the updater: set GlobalUpdateInfo global, clean up old binary,
/// start background checker. Called by the host app at startup.
/// `app_version` should be the host application's version (from root Cargo.toml).
#[cfg(feature = "gpui-ui")]
pub fn init(app_version: &str, cx: &mut gpui::App) {
    if let Err(error) = installer::remember_launch_path() {
        log::warn!("Failed to resolve the launch path; restart may fail: {error}");
    }
    installer::cleanup_old_binary();

    let update_info = UpdateInfo::for_desktop(app_version.to_string());
    cx.set_global(GlobalUpdateInfo(update_info));

    if let Some(checkout) = detect_local_checkout() {
        let state = cx.new(|_| LocalBuildState::new(checkout));
        cx.set_global(GlobalLocalBuild(state));
    }
}
