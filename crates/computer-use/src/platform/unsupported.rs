//! Fallback backend for unsupported targets (e.g. Android).

use crate::contract::{
    ActionOutcome, AppSnapshot, AppSummary, ClickRequest, CuaError, CuaResult, DragRequest,
    ElementIdentity, ObserveRequest, PlatformBackend, PressKeyRequest, Rect, ScrollRequest,
    SecondaryActionRequest, SetValueRequest, TypeTextRequest, WindowSummary,
};
use async_trait::async_trait;

pub struct UnsupportedBackend;

#[async_trait]
impl PlatformBackend for UnsupportedBackend {
    fn platform_name(&self) -> &'static str {
        std::env::consts::OS
    }

    async fn list_apps(&self) -> CuaResult<Vec<AppSummary>> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn list_windows(&self, _app: &str) -> CuaResult<Vec<WindowSummary>> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn get_app_state(&self, _req: &ObserveRequest) -> CuaResult<AppSnapshot> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn click(
        &self,
        _req: &ClickRequest,
        _target: Option<&ElementIdentity>,
        _window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn perform_secondary_action(
        &self,
        _req: &SecondaryActionRequest,
        _target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn scroll(
        &self,
        _req: &ScrollRequest,
        _target: Option<&ElementIdentity>,
        _window_bounds: Option<Rect>,
    ) -> CuaResult<ActionOutcome> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn drag(&self, _req: &DragRequest, _window_bounds: Rect) -> CuaResult<ActionOutcome> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn type_text(&self, _req: &TypeTextRequest) -> CuaResult<ActionOutcome> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn press_key(&self, _req: &PressKeyRequest) -> CuaResult<ActionOutcome> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn set_value(
        &self,
        _req: &SetValueRequest,
        _target: &ElementIdentity,
    ) -> CuaResult<ActionOutcome> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }

    async fn read_element_value(
        &self,
        _app: &str,
        _window_id: Option<&str>,
        _target: &ElementIdentity,
    ) -> CuaResult<Option<String>> {
        Err(CuaError::Unsupported(format!(
            "computer-use is not supported on {}",
            std::env::consts::OS
        )))
    }
}
