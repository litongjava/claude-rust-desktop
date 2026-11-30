//! Managed background work of a session, shared by the print/SDK wait loops
//! and the foreground `sleep` guard.
//!
//! Managed work is a running managed shell, a running monitor or an owned
//! background agent job. A `Bash(detach: true)` service is unmanaged: it never
//! keeps a one-shot frontend alive and never blocks a foreground wait.

use serde_json::json;
use std::path::Path;

/// One managed background task that has not finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningTask {
    pub id: String,
    pub subject: String,
    /// shell, monitor or agent.
    pub kind: &'static str,
}

/// Managed background work this session has not finished. An unreadable task
/// store is "nothing known": callers must not block a turn on a failed probe.
pub fn running(root: &Path, session: &str) -> Vec<RunningTask> {
    let mut tasks = Vec::new();
    if let Ok(listing) =
        super::tasks::execute_for_session("TaskList", json!({}), root, session)
    {
        for task in listing["tasks"].as_array().into_iter().flatten() {
            let Some(id) = task["id"].as_str().filter(|id| !id.is_empty()) else {
                continue;
            };
            let subject = task["subject"]
                .as_str()
                .unwrap_or("Background command")
                .to_owned();
            // The recorded row alone can be stale: a killed owner leaves its
            // task at `running`. The same heartbeat and owner-lease rule the
            // shell tool uses decides whether anything can still finish.
            let status = super::background_shell::task_status(root, session, task)
                .unwrap_or_else(|_| task["status"].as_str().unwrap_or("unknown").to_owned());
            let monitor = task["metadata"]["monitor"] == true;
            // A monitor row is `running` from just after its heartbeat appears
            // until it finishes; a `pending` row without a fresh heartbeat can
            // no longer finish.
            let active =
                (monitor || task["metadata"]["managed_shell"] == true) && status == "running";
            if active {
                tasks.push(RunningTask {
                    id: id.to_owned(),
                    subject,
                    kind: if monitor { "monitor" } else { "shell" },
                });
            }
        }
    }
    if let Ok(jobs) = crate::services::background_sessions::owned_running_jobs(root, session) {
        for job in jobs {
            tasks.push(RunningTask {
                id: job.id,
                subject: job.title,
                kind: "agent",
            });
        }
    }
    tasks
}

/// The refusal for a foreground command that waits with `sleep` while this
/// session still has managed background work. `None` when the command is not a
/// leading wait, when no session context exists, or when nothing is running.
pub(crate) fn foreground_wait_refusal(command: &str) -> Option<String> {
    let wait = super::sleep_guard::foreground_wait(command)?;
    let (root, session) = super::background_shell::CONTEXT
        .try_with(Clone::clone)
        .ok()
        .flatten()?;
    let running = running(&root, &session);
    if running.is_empty() {
        return None;
    }
    let mut tasks = String::new();
    for task in &running {
        tasks.push_str(&format!("\n- {} [{}] {}", task.id, task.kind, task.subject));
    }
    Some(format!(
        "Blocked a foreground `{}` wait: this session still has managed background work running:{tasks}\nEnd your turn (call no more tools) and the harness wakes you with a `<task-notification>`; waiting costs no tokens. Then read `<output-file>` with Read, Grep or a pipeline. Use the Monitor tool to filter live output, or drop the wait and read the log as it is now. Use `run_in_background: true` for a command that must keep running unattended.",
        wait.label()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::background_shell::scope;

    fn create(root: &Path, session: &str, subject: &str, metadata: serde_json::Value) -> String {
        let task = super::super::tasks::execute_for_shell_owner(
            "TaskCreate",
            json!({"subject":subject,"metadata":metadata}),
            root,
            session,
        )
        .unwrap();
        let id = task["id"].as_str().unwrap().to_owned();
        super::super::tasks::execute_for_shell_owner(
            "TaskUpdate",
            json!({"id":id,"status":"running"}),
            root,
            session,
        )
        .unwrap();
        let directory = root.join("tasks/shell").join(session).join(&id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("heartbeat"), b"alive").unwrap();
        id
    }

    #[test]
    fn running_lists_live_shells_and_monitors_only() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let shell = create(root.path(), &session, "build", json!({"managed_shell":true}));
        let monitor = create(root.path(), &session, "watch log", json!({"monitor":true}));
        let finished = create(root.path(), &session, "done", json!({"managed_shell":true}));
        super::super::tasks::execute_for_shell_owner(
            "TaskUpdate",
            json!({"id":finished,"status":"completed"}),
            root.path(),
            &session,
        )
        .unwrap();

        let live = running(root.path(), &session);
        let ids: Vec<&str> = live.iter().map(|task| task.id.as_str()).collect();
        assert!(ids.contains(&shell.as_str()), "{live:?}");
        assert!(ids.contains(&monitor.as_str()), "{live:?}");
        assert!(!ids.contains(&finished.as_str()), "{live:?}");
        assert!(live.iter().any(|task| task.kind == "shell" && task.subject == "build"));
        assert!(live.iter().any(|task| task.kind == "monitor" && task.subject == "watch log"));
        assert!(running(root.path(), &uuid::Uuid::new_v4().to_string()).is_empty());

        // A managed shell without a fresh heartbeat is not running any more.
        std::fs::remove_file(
            root.path().join("tasks/shell").join(&session).join(&shell).join("heartbeat"),
        )
        .unwrap();
        let live = running(root.path(), &session);
        assert!(!live.iter().any(|task| task.id == shell), "{live:?}");
    }

    #[tokio::test]
    async fn foreground_sleep_is_refused_only_with_live_managed_work() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let shell = create(root.path(), &session, "build", json!({"managed_shell":true}));
        let data = root.path().to_path_buf();
        let refusal = scope(Some((data.clone(), session.clone())), async {
            foreground_wait_refusal("sleep 30; tail stdout.log")
        })
        .await
        .expect("a live managed shell refuses the wait");
        assert!(refusal.contains(&shell), "{refusal}");
        assert!(refusal.contains("End your turn"), "{refusal}");
        assert!(refusal.contains("run_in_background: true"), "{refusal}");
        assert!(scope(Some((data.clone(), session.clone())), async {
            foreground_wait_refusal("cargo test sleep")
        })
        .await
        .is_none());
        assert!(scope(Some((data.clone(), session)), async {
            foreground_wait_refusal("tail -n 30 stdout.log | grep FAIL")
        })
        .await
        .is_none());
        // Another session has no managed work of its own.
        assert!(scope(Some((data, uuid::Uuid::new_v4().to_string())), async {
            foreground_wait_refusal("sleep 30")
        })
        .await
        .is_none());
        // Outside an engine session the guard has no owner to protect.
        assert!(foreground_wait_refusal("sleep 30").is_none());
    }
}
