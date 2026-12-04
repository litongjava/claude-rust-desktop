//! Host-only entry to the member's normal Bash approval and managed shell.
//! The working directory and capture channel never come from tool JSON.
use super::*;
use crate::tools::{background_shell, bash_process, path_scope, sandbox};
use anyhow::{ensure, Context};
use std::{future::Future, path::Path};

pub(crate) type NetworkAsker = (sandbox::AskerGuard, mpsc::Receiver<sandbox::HostQuestion>);

pub(crate) struct ShellStarted {
    pub job: String,
    pub isolation: String,
    pub executable: String,
    id: String,
    input: Value,
    result: Value,
    contexts: Option<Vec<String>>,
    asker: Option<NetworkAsker>,
}

impl ToolLoopExecutor {
    fn prepare_pinned<'a>(
        &'a mut self,
        input: &'a Value,
        id: &'a str,
    ) -> futures::future::BoxFuture<'a, PreparedCall> {
        Box::pin(self.prepare_tool_call_with("Bash", input, id, id))
    }

    pub(crate) async fn start_pinned_shell(
        &mut self,
        root: &Path,
        session: &str,
        cwd: &Path,
        mut input: Value,
        observer: bash_process::ShellObservation,
    ) -> Result<ShellStarted> {
        ensure!(
            self.conv_id.as_deref() == Some(session)
                && self
                    .search_config_path
                    .as_deref()
                    .and_then(crate::data_layout::data_root_of)
                    == Some(root),
            "Pinned shell must use its admitted member executor"
        );
        self.sync_parent_permission_mode();
        let manager = self
            .permission_manager
            .clone()
            .context("Missing member permission decision")?;
        let workspace = self.workspace_cwd.clone();
        let policy_now = || {
            sandbox::effective_policy(
                &sandbox::settings(root, Path::new(&workspace)),
                cwd,
                root,
                &[observer.output_dir().into()],
                manager.get_mode(),
            )
        };
        let policy = policy_now();
        let backend = policy.as_ref().and_then(sandbox::available_backend);
        if policy.is_some() && backend.is_none() {
            input["dangerouslyDisableSandbox"] = json!(true);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let prepared = self.prepare_pinned(&input, &id).await;
        let approved = match prepared.step {
            CallStep::Builtin(actual, approved) => {
                ensure!(
                    actual == input,
                    "Approved command differs from the pinned plan"
                );
                approved
            }
            CallStep::Finished(ran) => {
                let (_, reason, _) = self
                    .complete_tool_call_with("Bash", &id, prepared.pre_contexts, ran)
                    .await;
                anyhow::bail!("Member shell admission: {reason}");
            }
        };
        ensure!(
            policy_now() == policy,
            "Member sandbox policy changed during authorization"
        );
        if self.super_agent_member == Some(crate::super_agent::MemberRole::Tester) {
            let runtime = self
                .super_agent
                .as_ref()
                .context("Missing Tester runtime")?;
            crate::super_agent::tester::assignment::authorize_tool(
                runtime,
                "CrpRunTest",
                &Value::Null,
            )?;
        }
        let mut actual = input.clone();
        if let Some(policy) = policy {
            if backend.is_some() {
                actual["__sandbox"] = policy;
            } else {
                ensure!(
                    policy["allow_unsandboxed"] != false,
                    "Member policy forbids unsandboxed commands"
                );
            }
        }
        let asker = backend.and_then(|_| sandbox::register_asker(&actual["__sandbox"]));
        let cwd = cwd.to_str().context("Unrepresentable test directory")?;
        let launched: futures::future::BoxFuture<'_, Result<Value>> =
            Box::pin(background_shell::scope(
                Some((root.into(), session.into())),
                bash_process::OBSERVATION.scope(
                    observer,
                    path_scope::with_permissions(
                        Some(manager),
                        path_scope::approved_auto_call(
                            "Bash",
                            &actual,
                            cwd,
                            approved,
                            crate::tools::tool_bash_async(actual.clone(), cwd),
                        ),
                    ),
                ),
            ));
        let launched = launched.await?;
        let shell_id = launched["task_id"]
            .as_str()
            .with_context(|| format!("Member shell did not start: {launched}"))?
            .to_owned();
        Ok(ShellStarted {
            job: shell_id,
            executable: launched["shell_path"]
                .as_str()
                .context("Missing shell executable")?
                .into(),
            isolation: backend.unwrap_or("unsandboxed").into(),
            id,
            input,
            result: launched,
            contexts: prepared.pre_contexts,
            asker,
        })
    }

    pub(crate) async fn wait_pinned_shell<T>(
        &mut self,
        started: ShellStarted,
        post: oneshot::Sender<bool>,
        done: impl Future<Output = T>,
    ) -> T {
        let (_, _, blocked) = self
            .complete_tool_call_with(
                "Bash",
                &started.id,
                started.contexts,
                (started.input, started.result.to_string(), false),
            )
            .await;
        let _ = post.send(!blocked);
        let asker = started.asker;
        tokio::pin!(done);
        if let Some((_guard, mut questions)) = asker {
            loop {
                tokio::select! {
                    result = &mut done => return result,
                    Some((host,reply)) = questions.recv() => { let _ = reply.send(self.approve_sandbox_host(&host).await); }
                }
            }
        }
        done.await
    }
}
