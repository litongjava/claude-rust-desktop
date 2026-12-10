use super::AppState;

pub mod system;
pub mod chat;
mod chat_admission;
pub mod generation_runs;
mod input_queue;
mod permission_watch;
pub mod conversations;
pub mod tools;
pub mod projects;
pub mod uploads;
pub mod providers;
pub mod search_settings;
pub mod shell_settings;
pub mod config;
mod design;
mod permission_mode;
pub mod skills;
pub mod tasks;
mod scheduled_tasks;
pub mod mcp;
mod mcp_manage;
pub mod engines;
pub mod research;
pub mod git;
pub mod terminal;
pub mod process;
pub mod clipboard;
pub mod notification;
pub mod logs;
pub mod analytics;
pub mod memory;
pub mod watcher;
pub mod updater;
pub mod worktrees;
pub mod agents;
pub mod filesystem;
pub mod ide;
pub mod h5;
pub mod im;
pub mod costs;
pub mod preview;
pub mod workflow;
pub mod sync;
pub mod workspace_files;
pub mod caveman;
pub mod customization;
pub mod computer_use;
pub mod peripheral;
mod knowledge;
pub mod github;
pub mod mcp_endpoint;

mod subagents;

use axum::Router;

pub fn build_all_routes(knowledge: std::sync::Arc<crate::knowledge::KnowledgeBase>) -> Router<AppState> {
    Router::new()
        .merge(system::routes())
        .merge(customization::routes())
        .merge(computer_use::routes())
        .merge(chat::routes())
        .merge(input_queue::routes())
        .merge(conversations::routes())
        .merge(subagents::routes())
        .merge(tools::routes())
        .merge(projects::routes())
        .merge(uploads::routes())
        .merge(providers::routes())
        .merge(search_settings::routes())
        .merge(shell_settings::routes())
        .merge(config::routes())
        .merge(design::routes())
        .merge(permission_mode::routes())
        .merge(skills::routes())
        .merge(tasks::routes())
        .merge(scheduled_tasks::routes())
        .merge(mcp::routes())
        .merge(mcp_manage::routes())
        .merge(engines::routes())
        .merge(research::routes())
        .merge(git::routes())
        .merge(terminal::routes())
        .merge(process::routes())
        .merge(clipboard::routes())
        .merge(notification::routes())
        .merge(logs::routes())
        .merge(analytics::routes())
        .merge(memory::routes())
        .merge(watcher::routes())
        .merge(updater::routes())
        .merge(worktrees::routes())
        .merge(agents::routes())
        .merge(filesystem::routes())
        .merge(ide::routes())
        .merge(h5::routes())
        .merge(im::routes())
        .merge(costs::routes())
        .merge(preview::routes())
        .merge(workflow::routes())
        .merge(sync::routes())
        .merge(workspace_files::routes())
        .merge(caveman::routes())
        .merge(peripheral::routes())
        .merge(knowledge::routes(knowledge))
}
