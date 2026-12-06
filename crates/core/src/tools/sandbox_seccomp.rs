//! The seccomp filter of the Linux sandbox. It is installed in the child
//! right before it executes bwrap, so bwrap and everything it starts inherit
//! it; a filter can only be tightened later, never removed. Refused calls
//! fail with EPERM instead of killing the process.
//!
//! Always refused: `ptrace` and `process_vm_*` (reading or steering other
//! processes), `io_uring_*` (which performs I/O outside these checks), and
//! the `TIOCSTI`/`TIOCLINUX` ioctls that push input into a terminal.
//! Without network only Unix and netlink sockets can be created (bwrap
//! configures the namespace's loopback over netlink); otherwise only vsock
//! is refused. The domain-filtering bridge adds a second filter for the
//! command it starts: no new Unix sockets, so the command cannot reach other
//! services on the host by socket path, while `socketpair` keeps working.

use libc::sock_filter;

/// Which socket families `socket()` may create.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sockets {
    Only(&'static [i32]),
    Except(&'static [i32]),
}

/// The filter for bwrap and the sandboxed command.
pub fn outer(network: bool) -> Sockets {
    if network {
        Sockets::Except(&[libc::AF_VSOCK])
    } else {
        Sockets::Only(&[libc::AF_UNIX, libc::AF_NETLINK])
    }
}

/// The extra filter the bridge installs for the command it runs.
pub const BRIDGED: Sockets = Sockets::Except(&[libc::AF_UNIX, libc::AF_VSOCK]);

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xC000_003E; // AUDIT_ARCH_X86_64
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xC000_00B7; // AUDIT_ARCH_AARCH64

const LOAD: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
const JEQ: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
#[cfg(target_arch = "x86_64")]
const JGE: u16 = 0x35; // BPF_JMP | BPF_JGE | BPF_K
const RET: u16 = 0x06; // BPF_RET | BPF_K
const ALLOW: u32 = 0x7fff_0000; // SECCOMP_RET_ALLOW
const REFUSE: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
// Offsets into struct seccomp_data.
const NR: u32 = 0;
const ARCH_FIELD: u32 = 4;
const ARG0: u32 = 16;
// The low half of the second argument; the kernel truncates ioctl commands
// to 32 bits, so the high half cannot hide one.
const ARG1: u32 = 24;
const TERMINAL_INPUT: [u32; 2] = [0x5412, 0x541C]; // TIOCSTI, TIOCLINUX

const REFUSED: [libc::c_long; 6] = [
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
];

fn op(code: u16, k: u32) -> sock_filter {
    sock_filter {
        code,
        jt: 0,
        jf: 0,
        k,
    }
}

fn jump(k: u32, jt: u8, jf: u8) -> sock_filter {
    sock_filter {
        code: JEQ,
        jt,
        jf,
        k,
    }
}

/// The BPF program for `sockets`.
pub fn program(sockets: Sockets) -> Vec<sock_filter> {
    let mut program = vec![
        op(LOAD, ARCH_FIELD),
        // Another ABI (32-bit compat) numbers its calls differently.
        jump(ARCH, 1, 0),
        op(RET, REFUSE),
        op(LOAD, NR),
    ];
    #[cfg(target_arch = "x86_64")]
    {
        // The x32 ABI shares the architecture with this bit set.
        program.push(sock_filter {
            code: JGE,
            jt: 0,
            jf: 1,
            k: 0x4000_0000,
        });
        program.push(op(RET, REFUSE));
    }
    for call in REFUSED {
        program.push(jump(call as u32, 0, 1));
        program.push(op(RET, REFUSE));
    }
    // ioctl(): refuse terminal input injection, allow the rest.
    let block = 1 + 2 * TERMINAL_INPUT.len() + 1;
    program.push(jump(libc::SYS_ioctl as u32, 0, block as u8));
    program.push(op(LOAD, ARG1));
    for request in TERMINAL_INPUT {
        program.push(jump(request, 0, 1));
        program.push(op(RET, REFUSE));
    }
    program.push(op(RET, ALLOW));
    let families: &[i32] = match sockets {
        Sockets::Only(families) | Sockets::Except(families) => families,
    };
    // socket(): load the family and decide; the block always returns.
    let block = 1 + 2 * families.len() + 1;
    program.push(jump(libc::SYS_socket as u32, 0, block as u8));
    program.push(op(LOAD, ARG0));
    let (listed, unlisted) = match sockets {
        Sockets::Only(_) => (ALLOW, REFUSE),
        Sockets::Except(_) => (REFUSE, ALLOW),
    };
    for family in families {
        program.push(jump(*family as u32, 0, 1));
        program.push(op(RET, listed));
    }
    program.push(op(RET, unlisted));
    program.push(op(RET, ALLOW));
    program
}

/// Sets no_new_privs and installs `program`. Only async-signal-safe calls:
/// it runs between fork and exec.
pub fn apply(program: &[sock_filter]) -> std::io::Result<()> {
    let filter = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_ptr() as *mut sock_filter,
    };
    // SAFETY: plain prctl calls with a filter that outlives them.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            || libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &filter as *const libc::sock_fprog,
            ) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Installs the filter in `command`'s child before it executes.
pub fn install(command: &mut tokio::process::Command, sockets: Sockets) {
    let program = program(sockets);
    // SAFETY: `apply` only calls prctl.
    unsafe {
        command.pre_exec(move || apply(&program));
    }
}

/// The same for a std command (the bridge's child).
pub fn install_std(command: &mut std::process::Command, sockets: Sockets) {
    use std::os::unix::process::CommandExt;
    let program = program(sockets);
    // SAFETY: `apply` only calls prctl.
    unsafe {
        command.pre_exec(move || apply(&program));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `script` under the filter in a fork of `sh`.
    fn run(sockets: Sockets, script: &str) -> std::process::Output {
        let mut command = std::process::Command::new("python3");
        command.args(["-c", script]);
        install_std(&mut command, sockets);
        command.output().unwrap()
    }

    const SOCKET: &str = "import socket,sys\ntry:\n    socket.socket(socket.AF_INET, socket.SOCK_STREAM)\n    print('inet')\nexcept PermissionError:\n    print('refused')\ntry:\n    socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\n    print('unix')\nexcept PermissionError:\n    print('refused')\nsocket.socketpair()\nprint('pair')\n";

    #[test]
    fn socket_families_follow_the_network_choice() {
        if crate::tools::lsp_servers::find_on_path("python3").is_none() {
            return;
        }
        let offline = run(outer(false), SOCKET);
        assert_eq!(
            String::from_utf8_lossy(&offline.stdout),
            "refused\nunix\npair\n"
        );
        let online = run(outer(true), SOCKET);
        assert_eq!(
            String::from_utf8_lossy(&online.stdout),
            "inet\nunix\npair\n"
        );
        let bridged = run(BRIDGED, SOCKET);
        assert_eq!(
            String::from_utf8_lossy(&bridged.stdout),
            "inet\nrefused\npair\n"
        );
    }

    #[test]
    fn tracing_and_io_uring_are_refused_with_eperm() {
        if crate::tools::lsp_servers::find_on_path("python3").is_none() {
            return;
        }
        let script = format!(
            "import ctypes,os\nlibc=ctypes.CDLL(None,use_errno=True)\nfor nr in ({},{},{}):\n    r=libc.syscall(nr,0,0,0,0,0)\n    print(r, ctypes.get_errno())\nfor request in (0x5412, 0x541C, 0x5401):\n    print(libc.ioctl(0, request, 0), ctypes.get_errno())\n",
            libc::SYS_ptrace,
            libc::SYS_io_uring_setup,
            libc::SYS_process_vm_readv
        );
        let out = run(outer(true), &script);
        let eperm = format!("-1 {}\n", libc::EPERM);
        // TCGETS (0x5401) still reaches the kernel: stdin is no terminal.
        let expected = format!("{}-1 {}\n", eperm.repeat(5), libc::ENOTTY);
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{out:?}");
    }
}
