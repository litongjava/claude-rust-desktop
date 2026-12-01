//! Consolidated integration tests.
//!
//! PTY, task input and TaskGet regressions. pty_worker stays separate from conpty_worker so a substring filter cannot match both.

mod interrupt_signals;
mod local_coordination_registry;
mod pty_worker;
mod recovery_result_contract;
mod task_input;
mod task_input_owner_death;
mod task_input_worker;
mod taskget_backends;
mod taskget_background;

#[path = "../../../core/tests/support/executable.rs"]
mod test_executable;
