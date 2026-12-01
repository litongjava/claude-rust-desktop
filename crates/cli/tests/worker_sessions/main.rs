//! Consolidated integration tests.
//!
//! Worker session, observation and live-write regressions. conpty_worker is here so Windows and macOS CI can filter it without matching pty_worker.

mod async_rewake;
mod background_supervisor_heartbeat;
mod background_wakeup;
mod conpty_worker;
mod live_observation;
mod live_writes_busy;
mod parked_sessions;
mod prompt_submit_stability;
mod session_messages;
mod session_trust;
mod session_worker;
mod worktree_startup;

#[path = "../../../core/tests/support/executable.rs"]
mod test_executable;
