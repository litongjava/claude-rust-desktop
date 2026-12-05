//! Consolidated integration tests.
//!
//! CLI tool surfaces and standalone command regressions.

mod applet;
mod apply_patch_tool;
mod batch;
mod github_tool;
mod initial_user_message;
mod memory_compaction;
mod memory_files;
mod output_errors;
mod peripheral;
mod skills;
mod standalone;

#[path = "../../../core/tests/support/executable.rs"]
mod test_executable;
