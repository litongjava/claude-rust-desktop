//! Frontend-independent engine shared by the terminal and desktop applications.

// Desktop-only modules are compiled out for the CLI build. The feature is on by
// default so the Desktop frontend and `cargo test -p deepseek-code-core` keep
// the full API.
pub mod tools;
pub use deepseek_code_toolscript as toolscript;
#[cfg(feature = "desktop")]
pub mod research;
pub mod prompt;
pub mod session_files;
pub mod mcp;
pub use deepseek_code_foundation::streaming;
#[cfg(feature = "desktop")]
pub mod task;
pub mod skills;
pub mod git;
#[cfg(feature = "desktop")]
pub mod github;
pub mod config;
pub mod modes;
pub use deepseek_code_foundation::data_layout;
pub use deepseek_code_foundation::fs;
pub mod terminal;
pub use deepseek_code_computer_use as computer_use;
pub use deepseek_code_computer_control as computer_control;
pub mod foreground;
#[cfg(feature = "desktop")]
pub mod process;
#[cfg(feature = "desktop")]
pub mod watcher;
#[cfg(feature = "desktop")]
pub mod clipboard;
#[cfg(feature = "desktop")]
pub mod notification;
pub use deepseek_code_foundation::logger;
pub mod worktree;
pub mod cli_commands;
#[cfg(feature = "desktop")]
pub mod ide;
#[cfg(feature = "desktop")]
pub mod analytics;
#[cfg(feature = "desktop")]
pub mod slash_commands;
pub use deepseek_code_foundation::cost_tracker;
pub mod native_engine;
pub mod ocr;
#[cfg(feature = "desktop")]
pub mod upload;
pub mod project_instructions;
#[cfg(feature = "desktop")]
pub mod ask_user;
#[cfg(feature = "desktop")]
pub mod document;
#[cfg(feature = "desktop")]
pub mod sandbox;
#[cfg(feature = "desktop")]
pub mod multiagent;
#[cfg(feature = "desktop")]
pub mod orchestration;
pub mod db;
pub mod permissions;
pub mod memory;
pub mod experience;
mod project_records;
pub mod project_knowledge;
#[cfg(feature = "desktop")]
pub mod scheduler;
pub use deepseek_code_foundation::diff;
#[cfg(feature = "desktop")]
pub mod im_integration;
pub use deepseek_code_foundation::cache;
pub mod prefetch;
pub mod metrics;
#[cfg(feature = "desktop")]
pub mod agent_bus;
#[cfg(feature = "desktop")]
pub mod preview_engine;
#[cfg(feature = "desktop")]
pub mod app_studio;
#[cfg(feature = "desktop")]
pub mod knowledge;
pub mod runtime;
pub mod services;

pub mod super_agent;

pub mod learning;
pub mod performance;
pub use deepseek_code_foundation::structured_output;

pub use deepseek_code_foundation::request_usage;

#[cfg(feature = "desktop")]
pub mod engine;

#[cfg(feature = "desktop")]
pub mod project;

#[cfg(test)]
#[path = "../tests/support/executable.rs"]
mod test_executable;
