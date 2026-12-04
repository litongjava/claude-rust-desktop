//! In-process POSIX/Bash shell execution powered by `brush-core`,
//! `brush-builtins`, and `brush-coreutils-builtins`, with a dedicated
//! Windows Job Object per execution so cancellation cleans up the entire
//! descendant process tree.
use anyhow::{anyhow, Result};
use brush_builtins::ShellBuilderExt as _;
use brush_core::builtins::{
    Builtin, ContentOptions, ContentType, Invocation, ParseArgs, Registration, UsageError,
};
use brush_core::commands::{compose_launch_request, ProgramEnvironment};
use brush_core::extensions::{
    DefaultErrorFormatter, DefaultProcessLauncher, DefaultTaskSpawner, ProcessLauncher,
    ShellExtensionsImpl,
};
use brush_core::openfiles::{self, OpenFile, OpenFiles};
use brush_core::processes::{ChildProcess, LaunchRequest, ProcessWaitResult};
use brush_core::{
    ExecutionContext, ExecutionResult, ProfileLoadBehavior, RcLoadBehavior, Shell, ShellFd,
};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Command-line flag used when `dcl` re-enters itself to run a bundled
/// uutils coreutil with full OS stdio piping and redirection.
pub const BUNDLED_COREUTIL_FLAG: &str = "--dcl-brush-coreutil";

/// Command-line flag used when `dcl` re-enters itself as an isolated child
/// `brush` process (for `detach`, `Monitor`, or OS sandbox).
pub const EXEC_ROLE_FLAG: &str = "--exec-brush";

static BUNDLED_COREUTILS_ENABLED: AtomicBool = AtomicBool::new(false);

/// Call at startup from binaries (such as `dcl`) that handle
/// [`run_internal_role`] before initializing the runtime.
pub fn enable_bundled_coreutils() {
    BUNDLED_COREUTILS_ENABLED.store(true, Ordering::Release);
}

/// Whether the host binary registered support for internal `brush` roles.
pub fn internal_role_enabled() -> bool {
    BUNDLED_COREUTILS_ENABLED.load(Ordering::Acquire)
}

/// Handle internal `brush` self-re-entry roles before Tokio/CLI initialization.
/// Returns `Some(exit_code)` when this process was invoked as a `brush` role,
/// or `None` for normal startup.
pub fn run_internal_role() -> Option<i32> {
    let raw_args: Vec<OsString> = std::env::args_os().collect();
    let role = raw_args.get(1)?.to_str()?;
    if role == BUNDLED_COREUTIL_FLAG {
        return Some(run_bundled_coreutil(&raw_args[2..]));
    }
    if role == EXEC_ROLE_FLAG {
        enable_bundled_coreutils();
        return Some(run_exec_role(&raw_args[2..]));
    }
    None
}

/// Extra cross-platform GNU utilities bundled alongside `uutils/coreutils`.
const EXTRA_BUNDLED_UTILITIES: &[&str] = &["find", "xargs"];

fn bundled_utility_names() -> Vec<String> {
    let mut names: Vec<String> = brush_coreutils_builtins::bundled_commands()
        .into_keys()
        .collect();
    for &extra in EXTRA_BUNDLED_UTILITIES {
        if !names.iter().any(|n| n == extra) {
            names.push(extra.to_owned());
        }
    }
    names
}

/// Dispatch a bundled coreutil invocation (`args[0]` is the utility name,
/// e.g. `"ls"` or `"find"`). Returns the process exit code.
pub fn run_bundled_coreutil(args: &[OsString]) -> i32 {
    let Some(name) = args.first().and_then(|s| s.to_str()) else {
        eprintln!("brush: missing coreutil name");
        return 2;
    };
    if name == "find" {
        let owned: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        let deps = findutils::find::StandardDependencies::new();
        return findutils::find::find_main(&refs, &deps);
    }
    if name == "xargs" {
        let owned: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        return findutils::xargs::xargs_main(&refs);
    }
    let registry = brush_coreutils_builtins::bundled_commands();
    let Some(entry) = registry.get(name) else {
        eprintln!("brush: unknown bundled coreutil '{name}'");
        return 127;
    };
    entry(args.to_vec())
}

fn run_exec_role(args: &[OsString]) -> i32 {
    let mut pipefail = true;
    let mut command: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        match arg.as_ref() {
            "-o" => {
                if let Some(opt) = args.get(i + 1).and_then(|v| v.to_str()) {
                    if opt == "pipefail" {
                        pipefail = true;
                    }
                    i += 2;
                    continue;
                }
            }
            "-c" => {
                if let Some(cmd) = args.get(i + 1) {
                    command = Some(cmd.to_string_lossy().into_owned());
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let Some(script) = command else {
        eprintln!("brush: missing -c <command>");
        return 2;
    };
    let cwd = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("brush: cannot determine working directory: {err}");
            return 1;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("brush: failed to start runtime: {err}");
            return 1;
        }
    };
    runtime.block_on(async move {
        // `--exec-brush` is spawned as a standalone child process (for `detach: true`
        // or OS sandbox). Its caller owns any Job Object lifecycle; wrapping children
        // in a kill-on-close BrushJob here would immediately kill detached daemons
        // (e.g. `dsb server start`) as soon as the launcher command exits.
        let launcher = JobProcessLauncher { job: None };
        let mut builder = Shell::builder_with_extensions::<BrushExtensions>()
            .shell_name("brush".to_string())
            .process_launcher(launcher)
            .profile(ProfileLoadBehavior::Skip)
            .rc(RcLoadBehavior::Skip)
            .working_dir(cwd)
            .default_builtins(brush_builtins::BuiltinSet::BashMode);
        if pipefail {
            builder = builder.enable_option("pipefail");
        }
        let existing = brush_builtins::default_builtins::<BrushExtensions>(
            brush_builtins::BuiltinSet::BashMode,
        );
        for name in bundled_utility_names() {
            if !existing.contains_key(&name) {
                builder = builder.builtin(name, Registration::of::<BundledCoreutil>());
            }
        }
        let mut shell = match builder.build().await {
            Ok(s) => s,
            Err(err) => {
                eprintln!("brush: failed to initialize shell: {err}");
                return 1;
            }
        };
        match shell.run_dash_c_command(script).await {
            Ok(res) => u8::from(res.exit_code) as i32,
            Err(err) => {
                eprintln!("brush: {err}");
                1
            }
        }
    })
}

/// Dedicated OS process-tree tracker for one `brush` execution.
///
/// On Windows, wraps a dedicated Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)
/// so every external process (and all of its descendants) spawned by this
/// `brush` invocation is terminated cleanly on cancel/timeout/drop without
/// affecting the host `dcl` process.
pub(crate) struct BrushJob {
    #[cfg(windows)]
    handle: isize,
    #[cfg(not(windows))]
    pids: std::sync::Mutex<Vec<i32>>,
}

#[cfg(windows)]
impl BrushJob {
    pub(crate) fn new() -> Option<Arc<Self>> {
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let handle = CreateJobObjectW(None, None).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // Allow background daemons (such as `dsb` or `adb` server) that explicitly
            // request `CREATE_BREAKAWAY_FROM_JOB` to outlive a foreground command while
            // still terminating normal descendant trees on cancel/timeout/drop.
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            let _ = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            Some(Arc::new(Self {
                handle: handle.0 as isize,
            }))
        }
    }

    pub(crate) fn assign_pid(&self, pid: i32) {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };
        let Ok(pid) = u32::try_from(pid) else {
            return;
        };
        unsafe {
            if let Ok(proc_handle) =
                OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)
            {
                let _ = AssignProcessToJobObject(
                    HANDLE(self.handle as *mut std::ffi::c_void),
                    proc_handle,
                );
                let _ = CloseHandle(proc_handle);
            }
        }
    }

    pub(crate) fn terminate(&self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            let _ = TerminateJobObject(HANDLE(self.handle as *mut std::ffi::c_void), 1);
        }
    }
}

#[cfg(windows)]
impl Drop for BrushJob {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        unsafe {
            let _ = CloseHandle(HANDLE(self.handle as *mut std::ffi::c_void));
        }
    }
}

#[cfg(not(windows))]
impl BrushJob {
    pub(crate) fn new() -> Option<Arc<Self>> {
        Some(Arc::new(Self {
            pids: std::sync::Mutex::new(Vec::new()),
        }))
    }

    pub(crate) fn assign_pid(&self, pid: i32) {
        if let Ok(mut pids) = self.pids.lock() {
            pids.push(pid);
        }
    }

    pub(crate) fn terminate(&self) {
        #[cfg(unix)]
        if let Ok(pids) = self.pids.lock() {
            for &pid in pids.iter() {
                if pid > 0 {
                    unsafe {
                        let _ = libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Default)]
struct JobProcessLauncher {
    job: Option<Arc<BrushJob>>,
}

impl ProcessLauncher for JobProcessLauncher {
    fn spawn(&self, request: LaunchRequest) -> std::result::Result<ChildProcess, std::io::Error> {
        let child = DefaultProcessLauncher.spawn(request)?;
        if let (Some(job), Some(pid)) = (&self.job, child.pid()) {
            job.assign_pid(pid);
        }
        Ok(child)
    }

    fn exec(&self, request: LaunchRequest) -> std::io::Error {
        DefaultProcessLauncher.exec(request)
    }
}

type BrushExtensions =
    ShellExtensionsImpl<DefaultErrorFormatter, JobProcessLauncher, DefaultTaskSpawner>;

/// Result of executing a command via `brush-core`.
#[derive(Debug)]
pub struct BrushOutput {
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub exit_code: i32,
    pub timed_out: bool,
    pub working_dir: PathBuf,
    pub duration_ms: u64,
}

struct BundledCoreutil {
    args: Vec<String>,
}

impl ParseArgs for BundledCoreutil {
    fn content(
        name: &str,
        _content_type: ContentType,
        _options: &ContentOptions,
    ) -> std::result::Result<String, brush_core::Error> {
        Ok(format!("{name}: bundled coreutils command"))
    }

    fn parse(invocation: Invocation<'_>) -> std::result::Result<Self, UsageError> {
        Ok(Self {
            args: invocation.args().iter().map(ToString::to_string).collect(),
        })
    }
}

impl<SE: brush_core::ShellExtensions> Builtin<SE> for BundledCoreutil {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: ExecutionContext<'_, SE>,
    ) -> std::result::Result<ExecutionResult, Self::Error> {
        let exe = std::env::current_exe()?;
        let mut launch_args = Vec::with_capacity(self.args.len() + 2);
        launch_args.push(BUNDLED_COREUTIL_FLAG.to_owned());
        launch_args.push(context.command_name.clone());
        launch_args.extend(self.args);

        let request = compose_launch_request(
            &context,
            &exe,
            &context.command_name,
            &launch_args,
            ProgramEnvironment::Command,
        );

        let mut child = context.shell.process_launcher().spawn(request)?;
        match child.wait().await? {
            ProcessWaitResult::Completed(res) => Ok(res),
            ProcessWaitResult::Stopped => Ok(ExecutionResult::new(148)),
        }
    }
}

const CAPTURE_LIMIT: usize = 1024 * 1024;
const CAPTURE_MARKER: &[u8] = b"\n... (capture truncated; middle omitted) ...\n";

fn read_bounded(mut reader: std::io::PipeReader, log_path: Option<PathBuf>) -> (Vec<u8>, bool) {
    let mut log_file = log_path.and_then(|p| std::fs::File::create(p).ok());
    let mut head = Vec::new();
    let mut tail = std::collections::VecDeque::new();
    let mut total = 0usize;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let slice = &buf[..n];
                let keep = n.min(CAPTURE_LIMIT.saturating_sub(total));
                total += n;
                if let Some(file) = log_file.as_mut() {
                    if keep > 0 {
                        let _ = file.write_all(&slice[..keep]);
                    }
                }
                let head_take = n.min((CAPTURE_LIMIT / 2).saturating_sub(head.len()));
                head.extend_from_slice(&slice[..head_take]);
                let tail_cap = CAPTURE_LIMIT - CAPTURE_LIMIT / 2;
                let rest = &slice[head_take.max(n.saturating_sub(tail_cap))..];
                let drop_n = (tail.len() + rest.len()).saturating_sub(tail_cap);
                tail.drain(..drop_n.min(tail.len()));
                tail.extend(rest.iter().copied());
            }
            Err(_) => break,
        }
    }
    let overflowed = total > CAPTURE_LIMIT;
    let mut out = head;
    if overflowed {
        out.extend_from_slice(CAPTURE_MARKER);
    }
    out.extend(tail);
    (out, overflowed)
}

fn format_stream(bytes: &[u8], overflowed: bool) -> (String, bool) {
    let text = String::from_utf8_lossy(bytes);
    let (preview, kept) = crate::performance::preview_with_ranges(&text, super::max_output_bytes());
    let truncated = overflowed || text.len() > kept.kept();
    (preview, truncated)
}

/// Execute a Bash command in-process using `brush-core` with a dedicated Job Object.
pub async fn execute(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    env_script: Option<&str>,
) -> Result<BrushOutput> {
    let command = command.to_owned();
    let cwd = cwd.to_path_buf();
    let env_script = env_script.map(str::to_owned);
    let job = BrushJob::new();
    tokio::spawn(async move {
        execute_inner(
            &command,
            &cwd,
            Some(timeout),
            env_script.as_deref(),
            None,
            None,
            job,
        )
        .await
    })
    .await
    .map_err(|e| anyhow!("brush task failed: {e}"))?
}

/// Handle to an in-process background `brush` OS thread and its dedicated Job Object.
pub(crate) struct BackgroundBrush {
    pub(crate) job: Option<Arc<BrushJob>>,
    pub(crate) rx: tokio::sync::oneshot::Receiver<Result<BrushOutput>>,
}

impl BackgroundBrush {
    /// Terminate every external child process spawned by this background `brush` thread.
    pub(crate) fn terminate(&self) {
        if let Some(job) = &self.job {
            job.terminate();
        }
    }
}

/// Spawn a dedicated internal OS thread running `brush-core` with its own Job Object,
/// teeing stdout/stderr live into `logs`.
pub(crate) fn spawn_background_thread(
    command: String,
    cwd: PathBuf,
    timeout: Option<Duration>,
    env_script: Option<String>,
    logs: (PathBuf, PathBuf),
    stdin_file: Option<std::fs::File>,
) -> Result<BackgroundBrush> {
    let job = BrushJob::new();
    let job_for_thread = job.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("dcl-brush-bg".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let outcome = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt.block_on(execute_inner(
                    &command,
                    &cwd,
                    timeout,
                    env_script.as_deref(),
                    Some(logs),
                    stdin_file,
                    job_for_thread,
                )),
                Err(err) => Err(anyhow!("Failed to start brush background runtime: {err}")),
            };
            let _ = tx.send(outcome);
        })
        .map_err(|e| anyhow!("Failed to spawn brush background thread: {e}"))?;
    Ok(BackgroundBrush { job, rx })
}

/// Handle to an in-process `Monitor` `brush` OS thread with streaming pipes
/// and a dedicated Job Object.
pub(crate) struct MonitorBrush {
    pub(crate) job: Option<Arc<BrushJob>>,
    pub(crate) stdout: std::io::PipeReader,
    pub(crate) stderr: std::io::PipeReader,
    pub(crate) exit_rx: tokio::sync::oneshot::Receiver<i32>,
}

/// Spawn a dedicated internal OS thread running `brush-core` with its own Job Object,
/// returning live `stdout`/`stderr` pipes for `Monitor` line-by-line streaming.
pub(crate) fn spawn_monitor_thread(
    command: String,
    cwd: PathBuf,
    env_script: Option<String>,
) -> Result<MonitorBrush> {
    let (stdout_reader, stdout_writer) =
        std::io::pipe().map_err(|e| anyhow!("Cannot create brush monitor stdout pipe: {e}"))?;
    let (stderr_reader, stderr_writer) =
        std::io::pipe().map_err(|e| anyhow!("Cannot create brush monitor stderr pipe: {e}"))?;
    let stdin_open =
        openfiles::null().map_err(|e| anyhow!("Cannot open null stdin for brush monitor: {e}"))?;
    let job = BrushJob::new();
    let job_for_thread = job.clone();
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
    let script = match env_script {
        Some(env_script) => format!(
            "{{\n{env_script}\n}} && eval '{}'",
            command.replace('\'', "'\"'\"'")
        ),
        None => command,
    };

    std::thread::Builder::new()
        .name("dcl-brush-mon".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let code = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt.block_on(async move {
                    let launcher = JobProcessLauncher {
                        job: job_for_thread,
                    };
                    let mut builder = Shell::builder_with_extensions::<BrushExtensions>()
                        .shell_name("brush".to_string())
                        .process_launcher(launcher)
                        .profile(ProfileLoadBehavior::Skip)
                        .rc(RcLoadBehavior::Skip)
                        .working_dir(cwd)
                        .default_builtins(brush_builtins::BuiltinSet::BashMode)
                        .enable_option("pipefail");
                    if BUNDLED_COREUTILS_ENABLED.load(Ordering::Acquire) {
                        let existing = brush_builtins::default_builtins::<BrushExtensions>(
                            brush_builtins::BuiltinSet::BashMode,
                        );
                        for name in bundled_utility_names() {
                            if !existing.contains_key(&name) {
                                builder =
                                    builder.builtin(name, Registration::of::<BundledCoreutil>());
                            }
                        }
                    }
                    let mut shell = match builder.build().await {
                        Ok(s) => s,
                        Err(err) => {
                            let mut w = stderr_writer;
                            let _ = writeln!(w, "Failed to initialize brush monitor: {err}");
                            return 1;
                        }
                    };
                    for key in [
                        "DEEPSEEK_CODE_WORKER_TOKEN",
                        "DEEPSEEK_CODE_WORKER_URL",
                        "DEEPSEEK_CODE_BRIDGE_TOKEN",
                    ] {
                        let _ = shell.env_mut().unset(key);
                    }
                    let files: Vec<(ShellFd, OpenFile)> = vec![
                        (OpenFiles::STDIN_FD, stdin_open),
                        (OpenFiles::STDOUT_FD, OpenFile::from(stdout_writer)),
                        (OpenFiles::STDERR_FD, OpenFile::from(stderr_writer)),
                    ];
                    shell.open_files_mut().update_from(files.into_iter());
                    match shell.run_dash_c_command(script).await {
                        Ok(res) => u8::from(res.exit_code) as i32,
                        Err(err) => {
                            if let Some(mut err_out) = shell.open_files().try_stderr().cloned() {
                                let _ = writeln!(err_out, "brush monitor error: {err}");
                            }
                            1
                        }
                    }
                }),
                Err(err) => {
                    let mut w = stderr_writer;
                    let _ = writeln!(w, "Failed to start brush monitor runtime: {err}");
                    1
                }
            };
            let _ = exit_tx.send(code);
        })
        .map_err(|e| anyhow!("Failed to spawn brush monitor thread: {e}"))?;

    Ok(MonitorBrush {
        job,
        stdout: stdout_reader,
        stderr: stderr_reader,
        exit_rx,
    })
}

async fn execute_inner(
    command: &str,
    cwd: &Path,
    timeout: Option<Duration>,
    env_script: Option<&str>,
    logs: Option<(PathBuf, PathBuf)>,
    stdin_file: Option<std::fs::File>,
    job: Option<Arc<BrushJob>>,
) -> Result<BrushOutput> {
    let started = Instant::now();
    let script = match env_script {
        Some(env_script) => format!(
            "{{\n{env_script}\n}} && eval '{}'",
            command.replace('\'', "'\"'\"'")
        ),
        None => command.to_owned(),
    };

    let (stdout_reader, stdout_writer) =
        std::io::pipe().map_err(|e| anyhow!("Cannot create brush stdout pipe: {e}"))?;
    let (stderr_reader, stderr_writer) =
        std::io::pipe().map_err(|e| anyhow!("Cannot create brush stderr pipe: {e}"))?;
    let stdin_open = match stdin_file {
        Some(file) => OpenFile::from(file),
        None => openfiles::null().map_err(|e| anyhow!("Cannot open null stdin for brush: {e}"))?,
    };

    let (stdout_log, stderr_log) = match logs {
        Some((out, err)) => (Some(out), Some(err)),
        None => (None, None),
    };
    let stdout_task =
        tokio::task::spawn_blocking(move || read_bounded(stdout_reader, stdout_log));
    let stderr_task =
        tokio::task::spawn_blocking(move || read_bounded(stderr_reader, stderr_log));

    let launcher = JobProcessLauncher { job: job.clone() };
    let mut builder = Shell::builder_with_extensions::<BrushExtensions>()
        .shell_name("brush".to_string())
        .process_launcher(launcher)
        .profile(ProfileLoadBehavior::Skip)
        .rc(RcLoadBehavior::Skip)
        .working_dir(cwd.to_path_buf())
        .default_builtins(brush_builtins::BuiltinSet::BashMode)
        .enable_option("pipefail");

    if BUNDLED_COREUTILS_ENABLED.load(Ordering::Acquire) {
        let existing = brush_builtins::default_builtins::<BrushExtensions>(
            brush_builtins::BuiltinSet::BashMode,
        );
        for name in bundled_utility_names() {
            if !existing.contains_key(&name) {
                builder = builder.builtin(name, Registration::of::<BundledCoreutil>());
            }
        }
    }

    let mut shell = builder
        .build()
        .await
        .map_err(|e| anyhow!("Failed to initialize brush shell: {e}"))?;

    for key in [
        "DEEPSEEK_CODE_WORKER_TOKEN",
        "DEEPSEEK_CODE_WORKER_URL",
        "DEEPSEEK_CODE_BRIDGE_TOKEN",
    ] {
        let _ = shell.env_mut().unset(key);
    }

    let files: Vec<(ShellFd, OpenFile)> = vec![
        (OpenFiles::STDIN_FD, stdin_open),
        (OpenFiles::STDOUT_FD, OpenFile::from(stdout_writer)),
        (OpenFiles::STDERR_FD, OpenFile::from(stderr_writer)),
    ];
    shell.open_files_mut().update_from(files.into_iter());

    let run_result = match timeout {
        Some(limit) => tokio::time::timeout(limit, shell.run_dash_c_command(script))
            .await
            .map(Some)
            .unwrap_or(None),
        None => Some(shell.run_dash_c_command(script).await),
    };
    let working_dir = shell.working_dir().to_path_buf();

    let (exit_code, timed_out) = match run_result {
        Some(Ok(exec_res)) => (u8::from(exec_res.exit_code) as i32, false),
        Some(Err(err)) => {
            let mut err_out = shell.open_files().try_stderr().cloned();
            if let Some(ref mut w) = err_out {
                let _ = writeln!(w, "brush error: {err}");
            }
            (1, false)
        }
        None => {
            if let Some(job) = &job {
                job.terminate();
            }
            (124, true)
        }
    };

    // Drop the shell to close write ends of pipes so reader tasks finish cleanly.
    drop(shell);

    let (stdout_bytes, stdout_over) = stdout_task.await.unwrap_or_default();
    let (stderr_bytes, stderr_over) = stderr_task.await.unwrap_or_default();
    let (stdout, stdout_truncated) = format_stream(&stdout_bytes, stdout_over);
    let (mut stderr, stderr_truncated) = format_stream(&stderr_bytes, stderr_over);
    if timed_out {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        if let Some(limit) = timeout {
            stderr.push_str(&format!(
                "Command timed out after {}ms",
                limit.as_millis()
            ));
        }
    }

    Ok(BrushOutput {
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        exit_code,
        timed_out,
        working_dir,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn brush_core_runs_scripts_pipes_and_tracks_working_dir() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub dir");
        std::fs::create_dir(&sub).unwrap();

        let out = execute(
            "echo \"name=$0\"; x=hello; if [ \"$x\" = hello ]; then echo \"ok:$x\"; fi; cd 'sub dir'; pwd",
            dir.path(),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap();

        assert_eq!(out.exit_code, 0, "stderr={}", out.stderr);
        assert!(!out.timed_out);
        assert!(out.stdout.contains("name=brush"), "stdout={}", out.stdout);
        assert!(out.stdout.contains("ok:hello"), "stdout={}", out.stdout);
        assert!(
            out.working_dir.ends_with("sub dir"),
            "working_dir={:?}",
            out.working_dir
        );
    }

    #[tokio::test]
    async fn brush_core_preserves_nonzero_exit_code_and_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let out = execute(
            "echo err_msg >&2; exit 7",
            dir.path(),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap();

        assert_eq!(out.exit_code, 7);
        assert!(out.stderr.contains("err_msg"), "stderr={}", out.stderr);
    }

    #[tokio::test]
    async fn brush_background_thread_writes_logs_and_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let out_log = dir.path().join("stdout.log");
        let err_log = dir.path().join("stderr.log");
        let bg = spawn_background_thread(
            "echo bg_hello; echo bg_err >&2".into(),
            dir.path().to_path_buf(),
            Some(Duration::from_secs(10)),
            None,
            (out_log.clone(), err_log.clone()),
            None,
        )
        .unwrap();
        let out = bg.rx.await.unwrap().unwrap();
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.contains("bg_hello"));
        assert!(out.stderr.contains("bg_err"));
        assert!(std::fs::read_to_string(&out_log).unwrap().contains("bg_hello"));
        assert!(std::fs::read_to_string(&err_log).unwrap().contains("bg_err"));
    }
}
