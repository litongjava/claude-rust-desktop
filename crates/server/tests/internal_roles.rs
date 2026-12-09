//! Detached and sandboxed Bash calls re-enter the host executable as `brush`;
//! the server binary must handle that role before parsing its own options.
use std::process::Command;

#[test]
fn dc_server_runs_the_brush_and_applet_roles() {
    let exe = env!("CARGO_BIN_EXE_dc-server");
    let brush = Command::new(exe)
        .args(["brush", "-c", "echo brush-role && exit 3"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&brush.stdout).trim(), "brush-role");
    assert_eq!(brush.status.code(), Some(3));

    let applet = Command::new(exe)
        .args(["applet", "echo", "applet-role"])
        .output()
        .unwrap();
    assert!(applet.status.success());
    assert_eq!(String::from_utf8_lossy(&applet.stdout).trim(), "applet-role");
}
