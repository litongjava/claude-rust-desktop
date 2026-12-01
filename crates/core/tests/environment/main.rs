//! Consolidated integration tests.
//!
//! Tests that mutate process-global environment variables. Run this target with --test-threads=1.

#[cfg(unix)]
mod executable_fixtures;
mod python_tool;
mod worker_environment;
