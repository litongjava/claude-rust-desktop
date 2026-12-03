//! Consolidated integration tests.
//!
//! Super-agent, ToolScript and team regressions.

#[cfg(target_os = "linux")]
#[path = "../support/linux_terminal.rs"]
#[allow(dead_code)]
mod linux_terminal;
mod agent_fork;
mod super_agent_child;
mod super_agent_review_loop;
mod super_agent_router;
mod super_agent_watcher;
mod teams;
mod toolscript_history;
mod toolscript_super_agent;

/// These host fixtures drive the orchestrator themselves, without a Router
/// model turn. Use the same lease and publication as a real execution owner.
fn router_policy(
    shard: &deepseek_code_core::db::session_store::SessionDb,
) -> std::sync::Arc<deepseek_code_core::permissions::PermissionManager> {
    let manager = deepseek_code_core::runtime::default_permissions();
    manager.set_mode(deepseek_code_core::permissions::PermissionMode::BypassPermissions);
    let lease = std::sync::Arc::new(shard.acquire_execution().unwrap());
    manager.own_router_policy(shard, &lease).unwrap();
    manager
}
