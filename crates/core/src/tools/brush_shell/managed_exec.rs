use super::{BrushExtensions, Builtin, ExecutionContext, ExecutionResult, ProcessLauncher as _};
use brush_core::commands::{compose_launch_request, ProgramEnvironment};
use brush_core::processes::ProcessWaitResult;
use brush_core::{ExecutionControlFlow, ExecutionExitCode};

/// Replace the embedded shell's script, never the process hosting the shell.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(super) struct ManagedExec {
    /// Start with an empty environment.
    #[arg(short = 'c')]
    empty_environment: bool,
    /// Prefix argv[0] with a dash.
    #[arg(short = 'l')]
    login: bool,
    /// Use NAME as argv[0].
    #[arg(short = 'a', value_name = "NAME", allow_hyphen_values)]
    argv0: Option<String>,
    #[arg(positional, double_dash = "automatic")]
    args: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(ManagedExec);

impl Builtin<BrushExtensions> for ManagedExec {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: ExecutionContext<'_, BrushExtensions>,
    ) -> Result<ExecutionResult, Self::Error> {
        let Some((command, args)) = self.args.split_first() else {
            // `exec >file` changes the shell's descriptors without ending it.
            let fds: Vec<_> = context.iter_fds().collect();
            context.shell.replace_open_files(fds.into_iter());
            return Ok(ExecutionResult::success());
        };
        let Some(program) = context.shell.resolve_external_command(command) else {
            return Ok(ExecutionExitCode::NotFound.into());
        };
        let mut argv0 = self.argv0.unwrap_or_else(|| command.clone());
        if self.login {
            argv0.insert(0, '-');
        }
        let env = if self.empty_environment {
            ProgramEnvironment::Empty
        } else {
            ProgramEnvironment::Exported
        };
        let mut request = compose_launch_request(&context, &program, &argv0, args, env);
        request.kill_on_drop = true;
        let mut child = match context.shell.process_launcher().spawn(request) {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ExecutionExitCode::NotFound.into());
            }
            Err(err) => return Err(err.into()),
        };
        // A successful exec discards the replaced shell's traps, including EXIT.
        *context.shell.traps_mut() = Default::default();
        let mut result = match child.wait().await? {
            ProcessWaitResult::Completed(result) => result,
            ProcessWaitResult::Stopped => ExecutionResult::stopped(),
        };
        result.next_control_flow = ExecutionControlFlow::ExitShell;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::brush_shell::{build_brush_shell, JobProcessLauncher};

    #[tokio::test]
    async fn embedded_launcher_refuses_raw_process_replacement_even_without_a_job() {
        let dir = tempfile::tempdir().unwrap();
        let mut shell = build_brush_shell(dir.path().into(), JobProcessLauncher::default(), true)
            .await
            .unwrap();
        let params = shell.default_exec_params();
        let ctx = ExecutionContext::new(&mut shell, "exec".into(), params);
        let request = compose_launch_request(
            &ctx,
            &dir.path().join("not-an-executable"),
            "fixture",
            &[] as &[String],
            ProgramEnvironment::Empty,
        );
        let error = ctx.shell.process_launcher().exec(request);
        assert!(
            error.to_string().contains("target was not started"),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_exec_preserves_options_fds_and_exit_flow() {
        use crate::tools::brush_shell::execute;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let out = execute(
            r#"exec >capture
               trap 'echo old-shell >&2; exit 42' EXIT
               export MARK=parent
               exec -c -a 'chosen name' /bin/sh -c 'echo "$0:${MARK-unset}"; echo diagnostic >&2; exit 7'
               echo unreachable"#,
            dir.path(),
            Duration::from_secs(5),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, 7, "{}", out.stderr);
        assert_eq!(out.stderr.trim(), "diagnostic");
        assert!(out.stdout.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("capture")).unwrap(),
            "chosen name:unset\n"
        );

        let out = execute(
            r#"s=$(exec /bin/echo inner; echo unreachable); echo "$s:outer""#,
            dir.path(),
            Duration::from_secs(5),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, 0, "{}", out.stderr);
        assert_eq!(out.stdout, "inner:outer\n");

        let out = execute(
            "exec /bin/sleep 30",
            dir.path(),
            Duration::from_millis(150),
            None,
        )
        .await
        .unwrap();
        assert!(out.timed_out);
        assert_eq!(out.exit_code, 124);
    }
}
