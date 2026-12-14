//! Automations: agent runs started by a schedule, a GitHub workflow run or a
//! Linear label, and the PR and Slack chores around them.
//!
//! This crate is the pure part: configuration, cron, run matching, the
//! decisions a firing makes and the state kept between ticks. The daemon's
//! `automations` loop does the I/O. See `docs/reference/automations.md`.

pub mod chores;
pub mod claims;
pub mod config;
pub mod cron;
pub mod github;
pub mod intake;
pub mod loops;
pub mod orchestrator;
pub mod plan;
pub mod project_run;
pub mod review_request;
pub mod state;

pub use chores::{FallbackKey, MainPullConfig, fable_fallback};
pub use config::*;
