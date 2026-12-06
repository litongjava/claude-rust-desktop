//! Isolated Win32 background desktop (`CreateDesktopW` + `SetThreadDesktop` + `CreateProcessW`).
//!
//! Runs a dedicated OS thread attached to the isolated desktop so `EnumWindows`,
//! `IUIAutomation`, `PrintWindow`, and `PostMessageW` operate completely off-screen
//! without disturbing the user's primary desktop or stealing focus.

use crate::contract::{CuaError, CuaResult, DesktopCloseOutcome, DesktopInfo, LaunchedProcess};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, SetThreadDesktop, DESKTOP_CONTROL_FLAGS, HDESK,
};
use windows::Win32::System::Threading::{
    CreateProcessW, OpenProcess, TerminateProcess, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    PROCESS_TERMINATE, STARTUPINFOW,
};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

// Standard Win32 DESKTOP_ALL_ACCESS (0x01FF | STANDARD_RIGHTS_REQUIRED = 0x000F01FF).
const DESKTOP_ALL_ACCESS: u32 = 0x000F_01FF;
static DESKTOP_SEQ: AtomicU64 = AtomicU64::new(1);

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

enum WorkerMsg {
    Run(Box<dyn FnOnce() + Send + 'static>),
    Shutdown,
}

pub struct IsolatedDesktop {
    name: String,
    desktop_path: String,
    hdesk_raw: isize,
    tx: mpsc::Sender<WorkerMsg>,
    thread: Option<std::thread::JoinHandle<()>>,
    launched_pids: Mutex<Vec<u32>>,
}

impl IsolatedDesktop {
    pub fn create(custom_name: Option<&str>) -> CuaResult<Self> {
        let name = match custom_name.map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => {
                if !n
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    return Err(CuaError::InvalidArgument(
                        "desktop name must contain only ASCII letters, digits, '-' or '_'".into(),
                    ));
                }
                n.to_string()
            }
            None => {
                let seq = DESKTOP_SEQ.fetch_add(1, Ordering::Relaxed);
                format!("dcl-agent-{}-{seq}", std::process::id())
            }
        };
        let desktop_path = format!("WinSta0\\{name}");
        let wide_name = to_wide_null(&name);

        let hdesk: HDESK = unsafe {
            CreateDesktopW(
                PCWSTR(wide_name.as_ptr()),
                PCWSTR::null(),
                None,
                DESKTOP_CONTROL_FLAGS(0),
                DESKTOP_ALL_ACCESS,
                None,
            )
            .map_err(|e| CuaError::Platform(format!("CreateDesktopW('{name}') failed: {e}")))?
        };
        let hdesk_raw = hdesk.0 as isize;

        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

        let thread_name = format!("cua-desktop-{name}");
        let handle = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let desk = HDESK(hdesk_raw as *mut std::ffi::c_void);
                let init = unsafe {
                    let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    SetThreadDesktop(desk)
                        .map_err(|e| format!("SetThreadDesktop failed: {e}"))
                };
                if let Err(err) = init {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
                let _ = ready_tx.send(Ok(()));

                while let Ok(msg) = rx.recv() {
                    match msg {
                        WorkerMsg::Run(job) => job(),
                        WorkerMsg::Shutdown => break,
                    }
                }
            })
            .map_err(|e| {
                unsafe {
                    let _ = CloseDesktop(hdesk);
                }
                CuaError::Platform(format!("failed to spawn desktop worker thread: {e}"))
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = handle.join();
                unsafe {
                    let _ = CloseDesktop(hdesk);
                }
                return Err(CuaError::Platform(err));
            }
            Err(_) => {
                let _ = handle.join();
                unsafe {
                    let _ = CloseDesktop(hdesk);
                }
                return Err(CuaError::Platform(
                    "isolated desktop thread exited before initialization".into(),
                ));
            }
        }

        Ok(Self {
            name,
            desktop_path,
            hdesk_raw,
            tx,
            thread: Some(handle),
            launched_pids: Mutex::new(Vec::new()),
        })
    }

    pub fn info(&self) -> DesktopInfo {
        DesktopInfo {
            name: self.name.clone(),
            desktop_path: self.desktop_path.clone(),
            active: true,
        }
    }

    /// Runs a blocking closure on the dedicated thread attached to this isolated desktop.
    pub async fn run<F, T>(&self, f: F) -> CuaResult<T>
    where
        F: FnOnce() -> CuaResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let (res_tx, res_rx) = tokio::sync::oneshot::channel::<CuaResult<T>>();
        self.tx
            .send(WorkerMsg::Run(Box::new(move || {
                let _ = res_tx.send(f());
            })))
            .map_err(|_| CuaError::Platform("isolated desktop worker is closed".into()))?;
        res_rx
            .await
            .map_err(|_| CuaError::Platform("isolated desktop worker dropped reply".into()))?
    }

    pub fn launch_process(&self, command: &str, args: &[String]) -> CuaResult<LaunchedProcess> {
        let cmd = command.trim();
        if cmd.is_empty() {
            return Err(CuaError::InvalidArgument("command is required".into()));
        }

        let mut cmdline = quote_win_arg(cmd);
        for arg in args {
            cmdline.push(' ');
            cmdline.push_str(&quote_win_arg(arg));
        }
        let mut wide_cmdline = to_wide_null(&cmdline);
        let mut wide_desktop = to_wide_null(&self.desktop_path);

        let mut si = STARTUPINFOW::default();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = PWSTR(wide_desktop.as_mut_ptr());
        let mut pi = PROCESS_INFORMATION::default();

        unsafe {
            CreateProcessW(
                PCWSTR::null(),
                PWSTR(wide_cmdline.as_mut_ptr()),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(0),
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            )
            .map_err(|e| {
                CuaError::Platform(format!(
                    "CreateProcessW('{cmdline}' on '{}') failed: {e}",
                    self.desktop_path
                ))
            })?;
            let pid = pi.dwProcessId;
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
            self.launched_pids.lock().unwrap().push(pid);
            Ok(LaunchedProcess {
                pid,
                command: cmd.to_string(),
                desktop_path: self.desktop_path.clone(),
            })
        }
    }

    pub fn close(mut self, terminate_processes: bool) -> DesktopCloseOutcome {
        let terminated_pids = if terminate_processes {
            self.terminate_launched()
        } else {
            Vec::new()
        };
        let name = self.name.clone();
        let _ = self.tx.send(WorkerMsg::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        unsafe {
            let _ = CloseDesktop(HDESK(self.hdesk_raw as *mut std::ffi::c_void));
        }
        DesktopCloseOutcome {
            closed: true,
            desktop_name: Some(name),
            terminated_pids,
        }
    }

    fn terminate_launched(&self) -> Vec<u32> {
        let pids = std::mem::take(&mut *self.launched_pids.lock().unwrap());
        let mut terminated = Vec::new();
        for pid in pids {
            unsafe {
                if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                    if TerminateProcess(handle, 0).is_ok() {
                        terminated.push(pid);
                    }
                    let _ = CloseHandle(handle);
                }
            }
        }
        terminated
    }
}

impl Drop for IsolatedDesktop {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let _ = self.terminate_launched();
            let _ = self.tx.send(WorkerMsg::Shutdown);
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            unsafe {
                let _ = CloseDesktop(HDESK(self.hdesk_raw as *mut std::ffi::c_void));
            }
        }
    }
}

fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        if ch == '"' {
            out.push_str("\\\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}
