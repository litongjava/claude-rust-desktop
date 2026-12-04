//! Own the alternate screen for the entire REPL, restoring it on every exit.
use crossterm::{
    cursor::MoveTo,
    execute,
    terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{self, IsTerminal};

/// Start the interactive session at the top of a clean terminal, before any
/// onboarding or hook output so that startup diagnostics remain visible.
pub fn prepare_screen() -> io::Result<()> {
    execute!(
        crate::terminal_output::stderr(),
        Clear(ClearType::All),
        Clear(ClearType::Purge),
        MoveTo(0, 0)
    )
}

#[derive(Default)]
pub struct ScreenMode {
    fullscreen: bool,
}
impl ScreenMode {
    /// Returns true when the new screen needs its transcript replayed.
    pub fn set(&mut self, mode: &str) -> io::Result<bool> {
        let fullscreen = mode == "fullscreen" && !crate::terminal::screen_reader();
        if fullscreen == self.fullscreen {
            return Ok(false);
        }
        if !io::stderr().is_terminal() {
            return Err(io::Error::other(
                "Fullscreen requires an interactive terminal",
            ));
        }
        if fullscreen {
            execute!(
                crate::terminal_output::stderr(),
                EnterAlternateScreen,
                Clear(ClearType::All),
                MoveTo(0, 0)
            )?;
        } else {
            execute!(crate::terminal_output::stderr(), LeaveAlternateScreen)?;
        }
        self.fullscreen = fullscreen;
        Ok(fullscreen)
    }
}
impl Drop for ScreenMode {
    fn drop(&mut self) {
        if self.fullscreen {
            let _ = execute!(crate::terminal_output::stderr(), LeaveAlternateScreen);
        }
    }
}

/// A blocked renderer may never run its raw-mode guard. Retain the original
/// console state and a restore lane before the first frontend can change it.
pub(crate) fn reserve_exit_restore() -> io::Result<Option<std::sync::mpsc::SyncSender<std::time::Instant>>> {
    if !io::stdin().is_terminal() { return Ok(None); }
    #[cfg(unix)]
    let restore = {
        use std::os::fd::{AsFd, AsRawFd};
        let tty = io::stdin().as_fd().try_clone_to_owned()?;
        let mut initial = std::mem::MaybeUninit::uninit();
        if unsafe { libc::tcgetattr(tty.as_raw_fd(), initial.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let initial = unsafe { initial.assume_init() };
        move || { unsafe { libc::tcsetattr(tty.as_raw_fd(), libc::TCSANOW, &initial) }; }
    };
    #[cfg(windows)]
    let restore = {
        let modes = ConsoleModes::capture();
        move || drop(modes)
    };
    let (send, receive) = std::sync::mpsc::sync_channel::<std::time::Instant>(1);
    std::thread::Builder::new().name("dcl-restore".into()).spawn(move || {
        if let Ok(end) = receive.recv() {
            std::thread::sleep(end.saturating_duration_since(std::time::Instant::now()));
            restore();
        }
    })?;
    Ok(Some(send))
}

/// Final safety net: restore the shell's exact console modes after all TUI guards.
#[cfg(windows)]
pub struct ConsoleModes(Vec<(usize, u32)>);
#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
    fn GetConsoleMode(handle: *mut std::ffi::c_void, mode: *mut u32) -> i32;
    fn SetConsoleMode(handle: *mut std::ffi::c_void, mode: u32) -> i32;
}
#[cfg(windows)]
impl ConsoleModes {
    pub fn capture() -> Self {
        let mut modes = Vec::new();
        for which in [-10i32, -11, -12] {
            unsafe {
                let handle = GetStdHandle(which as u32);
                let mut mode = 0;
                if GetConsoleMode(handle, &mut mode) != 0 {
                    modes.push((handle as usize, mode));
                }
            }
        }
        Self(modes)
    }
}
#[cfg(windows)]
impl Drop for ConsoleModes {
    fn drop(&mut self) {
        for &(handle, mode) in &self.0 {
            unsafe {
                SetConsoleMode(handle as *mut _, mode);
            }
        }
    }
}

/// Inline REPL output is ephemeral; persisted session history remains on disk.
pub struct ExitCleanup(pub bool);
impl Drop for ExitCleanup {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        use crossterm::{
            cursor::Show,
            event::{DisableBracketedPaste, DisableMouseCapture},
            style::ResetColor,
        };
        let _ = execute!(
            crate::terminal_output::stderr(),
            DisableMouseCapture,
            DisableBracketedPaste,
            ResetColor,
            Show
        );
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = execute!(
            crate::terminal_output::stderr(),
            Clear(ClearType::All),
            Clear(ClearType::Purge),
            MoveTo(0, 0)
        );
    }
}
