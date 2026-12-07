//! Cross-platform Accessibility-first Rust Computer Use engine for DeepSeek Code.

pub mod contract;
#[cfg(unix)]
pub mod ipc;
pub mod mcp;
pub mod platform;
pub mod session;

pub use contract::{
    ActionOutcome, AppSnapshot, AppSummary, ClickRequest, CuaError, CuaResult, DragRequest,
    ElementIdentity, ElementNode, MouseButton, ObserveRequest, PlatformBackend, PressKeyRequest,
    Rect, ScreenshotPayload, ScrollDirection, ScrollRequest, SecondaryActionRequest,
    SetValueRequest, TextLimit, TypeTextRequest, WindowSummary, DEFAULT_MAX_TREE_DEPTH,
    DEFAULT_MAX_TREE_NODES, DEFAULT_TEXT_LIMIT,
};
pub use platform::default_backend;
pub use session::{CuaSession, ToolDispatchResult};

/// Creates a new Computer Use session backed by the current platform's native implementation,
/// transparently delegating over the Unix socket to `DeepSeek Computer Use.app` when running.
pub fn new_session() -> CuaSession {
    CuaSession::new_with_helper_delegation(default_backend())
}

/// Creates a strictly local Computer Use session (never delegates to an external helper).
pub fn new_local_session() -> CuaSession {
    CuaSession::new(default_backend())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{encode_rgba_to_png, is_denied_password_manager, validate_png_dimensions};
    use async_trait::async_trait;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    struct MockBackend {
        value_state: Mutex<String>,
        fail_verify: bool,
    }

    impl MockBackend {
        fn new(initial: &str) -> Self {
            Self {
                value_state: Mutex::new(initial.to_string()),
                fail_verify: false,
            }
        }

        fn sample_png() -> Vec<u8> {
            let w = 200u32;
            let h = 120u32;
            let rgba = vec![128u8; (w * h * 4) as usize];
            encode_rgba_to_png(w, h, &rgba).unwrap()
        }
    }

    #[async_trait]
    impl PlatformBackend for MockBackend {
        fn platform_name(&self) -> &'static str {
            "mock"
        }

        async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
            Ok(vec![
                AppSummary {
                    name: "Notepad".into(),
                    pid: 101,
                    bundle_id: None,
                    process_name: Some("notepad".into()),
                    window_count: 1,
                },
                AppSummary {
                    name: "1Password".into(),
                    pid: 202,
                    bundle_id: Some("com.1password.1password".into()),
                    process_name: Some("1password".into()),
                    window_count: 1,
                },
            ])
        }

        async fn list_windows(&self, app: &str) -> CuaResult<Vec<WindowSummary>> {
            Ok(vec![WindowSummary {
                window_id: "0x1234".into(),
                title: format!("{app} - Untitled"),
                pid: 101,
                app_name: app.into(),
                bounds: Rect {
                    x: 10,
                    y: 20,
                    width: 800,
                    height: 600,
                },
                minimized: false,
                focused: true,
            }])
        }

        async fn get_app_state(&self, req: &ObserveRequest) -> CuaResult<AppSnapshot> {
            let elements = if req.include_ax {
                vec![ElementNode {
                    index: 0,
                    depth: 0,
                    role: "edit".into(),
                    name: "Editor".into(),
                    value: Some(self.value_state.lock().unwrap().clone()),
                    automation_id: "main-editor".into(),
                    runtime_id: "42.1".into(),
                    frame: Rect {
                        x: 0,
                        y: 0,
                        width: 400,
                        height: 200,
                    },
                    actions: vec!["SetValue".into()],
                    focused: true,
                    enabled: true,
                    editable: true,
                    is_password: false,
                }]
            } else {
                Vec::new()
            };
            let screenshot = if req.include_screenshot {
                Some(ScreenshotPayload {
                    png_bytes: Self::sample_png(),
                    width: 200,
                    height: 120,
                    mime_type: "image/png".into(),
                })
            } else {
                None
            };
            Ok(AppSnapshot {
                app: req.app.clone(),
                pid: 101,
                window_id: "0x1234".into(),
                window_title: "Notepad - Untitled".into(),
                window_bounds: Rect {
                    x: 10,
                    y: 20,
                    width: 800,
                    height: 600,
                },
                include_ax: req.include_ax,
                include_screenshot: req.include_screenshot,
                tree_truncated: false,
                elements,
                rendered_tree: String::new(),
                screenshot,
                notes: Vec::new(),
            })
        }

        async fn click(
            &self,
            _req: &ClickRequest,
            target: Option<&ElementIdentity>,
            _window_bounds: Option<Rect>,
        ) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("clicked {:?}", target.map(|t| t.index)),
                note: None,
                snapshot: None,
            })
        }

        async fn perform_secondary_action(
            &self,
            req: &SecondaryActionRequest,
            target: &ElementIdentity,
        ) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("performed {} on {}", req.action, target.index),
                note: None,
                snapshot: None,
            })
        }

        async fn scroll(
            &self,
            req: &ScrollRequest,
            _target: Option<&ElementIdentity>,
            _window_bounds: Option<Rect>,
        ) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("scrolled {:?}", req.direction),
                note: None,
                snapshot: None,
            })
        }

        async fn drag(&self, _req: &DragRequest, _window_bounds: Rect) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome {
                delivered: true,
                summary: "dragged".into(),
                note: None,
                snapshot: None,
            })
        }

        async fn type_text(&self, req: &TypeTextRequest) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("typed {}", req.text),
                note: None,
                snapshot: None,
            })
        }

        async fn press_key(&self, req: &PressKeyRequest) -> CuaResult<ActionOutcome> {
            Ok(ActionOutcome {
                delivered: true,
                summary: format!("pressed {}", req.key),
                note: None,
                snapshot: None,
            })
        }

        async fn set_value(
            &self,
            req: &SetValueRequest,
            _target: &ElementIdentity,
        ) -> CuaResult<ActionOutcome> {
            if !self.fail_verify {
                *self.value_state.lock().unwrap() = req.value.clone();
            }
            Ok(ActionOutcome {
                delivered: true,
                summary: "set value".into(),
                note: None,
                snapshot: None,
            })
        }

        async fn read_element_value(
            &self,
            _app: &str,
            _window_id: Option<&str>,
            _target: &ElementIdentity,
        ) -> CuaResult<Option<String>> {
            Ok(Some(self.value_state.lock().unwrap().clone()))
        }
    }

    #[test]
    fn password_managers_are_denied() {
        assert!(is_denied_password_manager("1Password"));
        assert!(is_denied_password_manager("com.bitwarden.desktop"));
        assert!(is_denied_password_manager("KeePassXC"));
        assert!(!is_denied_password_manager("Notepad"));
    }

    #[test]
    fn png_threshold_rejects_tiny_images() {
        let tiny = encode_rgba_to_png(16, 16, &vec![0u8; 16 * 16 * 4]).unwrap();
        assert!(validate_png_dimensions(&tiny).is_err());

        let ok = encode_rgba_to_png(200, 120, &vec![0u8; 200 * 120 * 4]).unwrap();
        assert_eq!(validate_png_dimensions(&ok).unwrap(), (200, 120));
    }

    #[tokio::test]
    async fn list_apps_filters_password_managers_and_denies_observation() {
        let session = CuaSession::new(Arc::new(MockBackend::new("")));
        let apps = session.list_apps().await.unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Notepad");

        let err = session
            .dispatch_tool("get_app_state", &json!({ "app": "1Password" }))
            .await
            .unwrap_err();
        assert!(matches!(err, CuaError::SafetyDenied(_)));
    }

    #[tokio::test]
    async fn selective_observation_enforces_at_least_one_and_invalidates_indexes() {
        let session = CuaSession::new(Arc::new(MockBackend::new("hello")));

        // Both false must fail.
        let err = session
            .dispatch_tool(
                "get_app_state",
                &json!({ "app": "Notepad", "include_ax": false, "include_screenshot": false }),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CuaError::InvalidArgument(_)));

        // AX-only populates index 0 and omits screenshot.
        let ax_only = session
            .dispatch_tool(
                "get_app_state",
                &json!({ "app": "Notepad", "include_ax": true, "include_screenshot": false }),
            )
            .await
            .unwrap();
        assert!(ax_only.screenshot.is_none());
        assert_eq!(ax_only.value["element_count"], 1);

        // Element click works with cached index 0.
        let clicked = session
            .dispatch_tool("click", &json!({ "app": "Notepad", "element_index": 0 }))
            .await
            .unwrap();
        assert_eq!(clicked.value["delivered"], true);

        // Screenshot-only on the same window preserves prior element indexes.
        let shot_only = session
            .dispatch_tool(
                "get_app_state",
                &json!({ "app": "Notepad", "include_ax": false, "include_screenshot": true }),
            )
            .await
            .unwrap();
        assert!(shot_only.screenshot.is_some());

        let still_ok = session
            .dispatch_tool("click", &json!({ "app": "Notepad", "element_index": 0 }))
            .await
            .unwrap();
        assert_eq!(still_ok.value["delivered"], true);

        // Without any prior AX snapshot, screenshot-only still cannot resolve indexes.
        session.reset().await;
        session
            .dispatch_tool(
                "get_app_state",
                &json!({ "app": "Notepad", "include_ax": false, "include_screenshot": true }),
            )
            .await
            .unwrap();
        let stale = session
            .dispatch_tool("click", &json!({ "app": "Notepad", "element_index": 0 }))
            .await
            .unwrap_err();
        assert!(matches!(stale, CuaError::StaleElement(_)));
    }

    #[tokio::test]
    async fn set_value_verifies_readback_and_fails_on_mismatch() {
        let session = CuaSession::new(Arc::new(MockBackend::new("old")));
        session
            .dispatch_tool(
                "get_app_state",
                &json!({ "app": "Notepad", "include_screenshot": false }),
            )
            .await
            .unwrap();
        let res = session
            .dispatch_tool(
                "set_value",
                &json!({ "app": "Notepad", "element_index": 0, "value": "updated text" }),
            )
            .await
            .unwrap();
        assert_eq!(res.value["delivered"], true);

        // Mismatch triggers VerificationFailed.
        let mut failing = MockBackend::new("stuck");
        failing.fail_verify = true;
        let bad_session = CuaSession::new(Arc::new(failing));
        bad_session
            .dispatch_tool(
                "get_app_state",
                &json!({ "app": "Notepad", "include_screenshot": false }),
            )
            .await
            .unwrap();
        let err = bad_session
            .dispatch_tool(
                "set_value",
                &json!({ "app": "Notepad", "element_index": 0, "value": "new" }),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CuaError::VerificationFailed(_)));
    }

    #[tokio::test]
    async fn mcp_server_handles_initialize_list_and_image_call() {
        let session = CuaSession::new(Arc::new(MockBackend::new("draft")));
        let init = mcp::handle_jsonrpc_message(
            &session,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "deepseek-code-computer-use");

        let list = mcp::handle_jsonrpc_message(
            &session,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .await
        .unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 14);

        let call = mcp::handle_jsonrpc_message(
            &session,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "get_app_state", "arguments": { "app": "Notepad" } }
            }),
        )
        .await
        .unwrap();
        let content = call["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["mimeType"], "image/png");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_ipc_delegates_dispatch_diagnostics_and_screenshots() {
        let dir = std::env::temp_dir().join(format!(
            "dcl-cua-ipc-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let sock = dir.join("helper.sock");
        let _ = std::fs::remove_file(&sock);

        let server_session = Arc::new(CuaSession::new(Arc::new(MockBackend::new("hello"))));
        let sock_clone = sock.clone();
        let server_handle = tokio::spawn(async move {
            let _ = ipc::serve_unix_socket(&sock_clone, server_session).await;
        });

        for _ in 0..40 {
            if ipc::ping_helper(&sock).await.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let ping = ipc::ping_helper(&sock).await.expect("helper pingable");
        assert_eq!(ping["alive"], true);

        let diag = ipc::try_dispatch_via_helper(&sock, "diagnostics", &json!({}))
            .await
            .expect("helper reachable")
            .expect("diagnostics ok");
        assert_eq!(diag.value["via_helper"], true);
        assert_eq!(diag.value["ready"], true);

        let state = ipc::try_dispatch_via_helper(
            &sock,
            "get_app_state",
            &json!({ "app": "Notepad", "include_ax": true, "include_screenshot": true }),
        )
        .await
        .expect("helper reachable")
        .expect("get_app_state ok");
        assert_eq!(state.value["app"], "Notepad");
        assert!(state.screenshot.is_some(), "screenshot bytes preserved over IPC");

        assert!(ipc::try_reset_via_helper(&sock).await);

        server_handle.abort();
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_isolated_desktop_launches_and_observes_mspaint() {
        let session = new_session();
        let desk = session
            .dispatch_tool("create_desktop", &json!({}))
            .await
            .unwrap();
        assert_eq!(desk.value["active"], true);

        let launched = session
            .dispatch_tool("launch_in_desktop", &json!({ "command": "mspaint.exe" }))
            .await
            .unwrap();
        assert!(launched.value["pid"].as_u64().unwrap_or(0) > 0);

        tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
        let apps = session
            .dispatch_tool("list_apps", &json!({}))
            .await
            .unwrap();
        let found = apps.value["apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"].as_str().unwrap_or("").eq_ignore_ascii_case("mspaint"));
        assert!(found, "expected mspaint on isolated desktop: {}", apps.value);

        let closed = session
            .dispatch_tool("close_desktop", &json!({ "terminate_processes": true }))
            .await
            .unwrap();
        assert_eq!(closed.value["closed"], true);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_backend_lists_apps_without_crashing() {
        let session = new_session();
        assert_eq!(session.platform_name(), "windows");
        let apps = session.list_apps().await.unwrap();
        // Should return a valid list (possibly empty in headless CI, non-empty on desktop).
        for app in &apps {
            assert!(!app.name.is_empty());
            assert!(app.pid > 0);
        }
    }
}
