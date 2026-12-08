//! Desktop Tauri command wrappers around `deepseek_code_server::peripheral`.

use anyhow::{Context, Result};
use deepseek_code_core::{
    db::session_store::GlobalSetting,
    runtime::RuntimePaths,
    services::{voice, Credentials, ServiceContext},
};
use serde_json::Value;
use std::sync::Arc;
use tauri::Manager;

pub use deepseek_code_server::peripheral::{run, MagicRequest, PeripheralHost, Request};

struct DesktopCredentials(tauri::AppHandle);

impl Credentials for DesktopCredentials {
    fn get(&self, name: &str) -> Result<String> {
        if let Ok(value) = std::env::var(name) {
            if !value.trim().is_empty() {
                return Ok(value);
            }
        }
        crate::secure_storage::SecureKeyStore::new()
            .get_service_credential(&self.0, name)?
            .filter(|s| !s.trim().is_empty())
            .with_context(|| format!("Credential {name} is not configured"))
    }
}

fn context(app: &tauri::AppHandle) -> Result<ServiceContext> {
    Ok(ServiceContext {
        paths: RuntimePaths::new(super::app_data_dir().map_err(anyhow::Error::msg)?)?,
        db: app
            .state::<Arc<deepseek_code_core::db::session_store::Stores>>()
            .inner()
            .clone(),
        credentials: Arc::new(DesktopCredentials(app.clone())),
    })
}

pub async fn shutdown(app: &tauri::AppHandle) {
    let host = app.state::<PeripheralHost>();
    host.shutdown().await;
}

#[tauri::command]
pub async fn peripheral_command(
    app: tauri::AppHandle,
    host: tauri::State<'_, PeripheralHost>,
    request: Request,
) -> Result<Value, String> {
    let context = context(&app).map_err(|e| e.to_string())?;
    run(context, &host, request).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub fn peripheral_credential(
    app: tauri::AppHandle,
    name: String,
    value: String,
) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 128
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err("Invalid credential name".into());
    }
    crate::secure_storage::SecureKeyStore::new()
        .set_service_credential(&app, &name, &value)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn peripheral_credential_delete(app: tauri::AppHandle, name: String) -> Result<(), String> {
    if !name.starts_with("STAGED_")
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err("Only staged peripheral credentials can be removed".into());
    }
    crate::secure_storage::SecureKeyStore::new()
        .delete_service_credential(&app, &name)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn voice_begin(
    app: tauri::AppHandle,
    host: tauri::State<'_, PeripheralHost>,
) -> Result<String, String> {
    let prepare = || -> Result<_> {
        let context = context(&app)?;
        let config: voice::VoiceConfig = context
            .global_setting(GlobalSetting::MachinePreference("voice"))?
            .context("请先在设置 → 服务与团队中配置音频转写后端")?;
        config.validate()?;
        context.credentials.get(&config.credential)?;
        let id = uuid::Uuid::new_v4().to_string();
        host.begin_voice_job(id.clone());
        Ok(id)
    };
    prepare().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn voice_cancel(host: tauri::State<'_, PeripheralHost>, id: String) {
    host.cancel_voice_job(&id);
}

/// Reads a raw-body voice upload: bytes plus `x-voice-id` and `x-voice-mime`.
fn voice_upload(request: &tauri::ipc::Request<'_>) -> Result<(String, Vec<u8>, String), String> {
    let tauri::ipc::InvokeBody::Raw(audio) = request.body() else {
        return Err("Expected the recording as raw bytes".into());
    };
    let header = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| format!("Missing {name} header"))
    };
    Ok((header("x-voice-id")?, audio.clone(), header("x-voice-mime")?))
}

#[tauri::command]
pub async fn voice_transcribe(
    app: tauri::AppHandle,
    host: tauri::State<'_, PeripheralHost>,
    request: tauri::ipc::Request<'_>,
) -> Result<String, String> {
    // The recording arrives as a raw IPC body; its job id and type ride in headers.
    let (id, audio, mime) = voice_upload(&request)?;
    let Some(mut cancellation) = host.subscribe_voice_job(&id) else {
        return Err("Recording was cancelled".into());
    };
    let result = async {
        let context = context(&app)?;
        tokio::select! {
            biased;
            _ = cancellation.changed() => Err(anyhow::anyhow!("Transcription was cancelled")),
            result = voice::transcribe(&context, audio, &mime) => result,
        }
    }
    .await
    .map_err(|e: anyhow::Error| e.to_string());
    host.remove_voice_job(&id);
    result
}
