use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::time::timeout;

fn default_true() -> bool { true }

/// Model families known to accept only text. Unknown IDs default to vision
/// because the endpoint, not local metadata, is the authority on input types.
///
/// Check image-specific markers first so multimodal members of an otherwise
/// text-only family (for example `deepseek-vl`, `qwen3-vl`, `glm-4.5v`) keep
/// image input. The embedded provider catalog is consulted for exact model IDs
/// before the family fallback, so new multimodal releases are not caught by a
/// legacy family substring. Keep the fallback list conservative: a false
/// negative sends an image and lets the provider report the error, while a
/// false positive silently prevents an image from ever reaching a capable
/// model.
pub fn default_supports_vision(model_id: &str) -> bool {
    // The trailing `[1M]` context selector belongs to the request, not the
    // model ID, so `deepseek-v4-pro[1M]` must classify like its base model.
    let base = one_million_context_base(model_id).unwrap_or(model_id);
    let full = base.trim().to_ascii_lowercase();
    // Image-specific markers win, so multimodal members of an otherwise
    // text-only family (for example `deepseek-vl`, `qwen3-vl`, `glm-4.5v`)
    // keep image input.
    const VISION_MARKERS: &[&str] = &[
        "vision", "multimodal", "-vl", "vl-", "vl.", "vl_", "omni", "pixtral",
        "llava", "internvl", "idefics", "molmo", "image", "-img", "img-",
        "glm-4v", "glm-4.1v", "glm-4.5v", "glm-4.6v", "glm-5v", "qwen-vl",
        "minimax-vl", "kimi-vl", "deepseek-vl", "dall-e", "sora", "flux",
        "stable-diffusion", "midjourney",
    ];
    if VISION_MARKERS.iter().any(|marker| full.contains(marker)) {
        return true;
    }
    // The embedded catalog is authoritative for every model it lists, so a
    // new multimodal version (deepseek-v4.1-flash, kimi-k2.6, qwen3.8-max,
    // glm-5.3-flash, minimax-m3, ...) is classified by its own entry rather
    // than by a legacy family substring.
    if let Some(supports_vision) = super::provider_runtime::catalog_supports_vision(&full) {
        return supports_vision;
    }
    // A custom gateway prefixes its own route (`my-proxy/deepseek-v4-pro`); the
    // bare model name after the last slash is what carries the capability.
    let bare = full.rsplit('/').next().unwrap_or(&full);
    if bare != full {
        if let Some(supports_vision) = super::provider_runtime::catalog_supports_vision(bare) {
            return supports_vision;
        }
    }
    // Only legacy or unknown families known to reject images. A family that is
    // merely suspected is left out: sending an image to a text-only endpoint
    // fails with a visible provider error, while marking a vision model
    // text-only would silently replace images with OCR.
    !is_known_text_only_fallback(bare)
}

fn is_known_text_only_fallback(id: &str) -> bool {
    // Exact IDs stay precise; `.` versions are deliberately not matched by the
    // dash-prefixed families, so `kimi-k2.5` and `qwen3.5` are not caught by
    // their legacy `kimi-k2` / `qwen3` ancestors.
    const EXACT: &[&str] = &[
        "deepseek-chat",
        "deepseek-reasoner",
        "deepseek-coder",
        "deepseek-flash",
        "deepseek-v3",
        "deepseek-v3.1",
        "deepseek-v3.2",
        "deepseek-r1",
        "deepseek-v4-pro",
        "deepseek-v4-flash",
        "glm-4",
        "glm-5",
        "kimi-k2",
        "minimax-m2",
        "qwen3",
        "qwen2.5",
        "gpt-4",
        "gpt-4-32k",
        "gpt-4-0314",
        "gpt-4-0613",
        "gpt-4-1106-preview",
        "gpt-4-0125-preview",
        "devstral-2512",
        "devstral-latest",
    ];
    const PREFIXES: &[&str] = &[
        "deepseek-chat-",
        "deepseek-reasoner-",
        "deepseek-coder-",
        "deepseek-v3-",
        "deepseek-v3.",
        "deepseek-r1-",
        "deepseek-v4-pro-",
        "deepseek-v4-flash-",
        "glm-4-",
        "glm-4.",
        "glm-5-",
        "kimi-k2-",
        "minimax-m2-",
        "minimax-m2.",
        "moonshot-v1",
        "qwen3-",
        "qwen2.5-",
        "llama-3.1",
        "llama-3.3",
        "gpt-oss",
        "gpt-3.5",
        "o3-mini",
        "mai-code-1-",
        "codestral",
        "devstral-medium",
        "devstral-small-250",
        "mistral-large-24",
        "mixtral",
        "voxtral",
        "nemotron-3-",
        "nemotron-nano-9b",
        "nemotron-super",
        "nemotron-ultra",
        "nova-micro",
        "command-r",
        "command-a",
        "granite",
    ];
    EXACT.contains(&id) || PREFIXES.iter().any(|prefix| id.starts_with(prefix))
}

/// Repair model metadata written before vision input became the default.
///
/// A stored `false` is trusted only for a family above. Any other model is
/// normalized to `true` so an old text-only default no longer contradicts the
/// request path, which sends images regardless of this flag.
pub fn normalize_model_vision(model: &mut ModelConfig) {
    if model.supports_vision == Some(false) && default_supports_vision(&model.id) {
        model.supports_vision = Some(true);
    }
    if model.supports_vision == Some(true) {
        model.supports_text = true;
    }
}

/// Only the documented trailing context selector is special; arbitrary custom
/// model IDs and other bracket suffixes remain opaque provider identifiers.
pub fn one_million_context_base(id: &str) -> Option<&str> {
    let end=id.len().checked_sub(4)?;
    if !id.get(end..)?.eq_ignore_ascii_case("[1m]") {return None;}
    let base=id[..end].trim_end();
    (!base.is_empty()).then_some(base)
}

pub fn resolve_model_selection(models:&[ModelConfig],id:&str)->Option<ModelConfig>{
    if let Some(model)=models.iter().find(|m|m.enabled&&m.id==id){return Some(model.clone().with_context_default());}
    let base=one_million_context_base(id)?;
    let mut model=models.iter().find(|m|m.enabled&&m.id==base)?.clone().with_context_default();
    model.context_window=Some(1_000_000);
    Some(model)
}

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_RETRIES: u32 = 3;
const RETRY_BASE_DELAY: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provider {
    #[serde(skip)]
    pub lease: Option<super::session_binding::ProviderLease>,
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub api_format: ApiFormat,
    #[serde(default)]
    pub builtin_id: Option<String>,
    pub models: Vec<ModelConfig>,
    pub enabled: bool,
    pub web_search_strategy: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApiFormat {
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "openai")]
    OpenAI,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    /// `preserve` (default) sends the image; `ocr_text` sends local OCR text.
    /// Unknown or absent values follow the known model capability.
    #[serde(default)]
    pub image_mode: Option<String>,
    pub supports_web_search: bool,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default = "default_true")]
    pub supports_text: bool,
    #[serde(default)]
    pub api: Option<String>,
    #[serde(skip)]
    pub effort: Option<String>,
    #[serde(default)]
    pub fast: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_replay: Option<crate::config::ReasoningReplay>,
}

/// Non-text input kinds that a request can carry. Images keep their own
/// `supports_vision` handling in the request validator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    Video,
    Audio,
    Pdf,
}

impl InputKind {
    pub fn key(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Pdf => "pdf",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Pdf => "PDF",
        }
    }
}

impl ModelConfig {
    /// Presets already cap a catalogue output limit at 32k. Keep the runtime
    /// fallback consistent so the context budget still leaves room for input.
    const MAX_STORED_OUTPUT: u32 = 32_000;

    /// Explicit provider configuration wins; otherwise the model family decides
    /// whether plaintext reasoning can be replayed across models.
    pub fn reasoning_replay(&self) -> crate::config::ReasoningReplay {
        self.reasoning_replay
            .unwrap_or_else(|| crate::config::ReasoningReplay::infer(&self.id))
    }

    fn with_context_default(mut self) -> Self {
        self.context_window = self
            .context_window
            .or_else(|| super::token_counter::TokenCounter::default_context_window(&self.id))
            .or_else(|| super::opencode_catalog::context_window(&self.id));
        if self.max_tokens.is_none() {
            self.max_tokens = super::opencode_catalog::max_tokens(&self.id)
                .map(|tokens| tokens.min(Self::MAX_STORED_OUTPUT));
        }
        if self.supports_vision.is_none() {
            self.supports_vision = super::opencode_catalog::supports_vision(&self.id);
        }
        self
    }

    /// `Some(false)` only when the stored catalogue declares the model and
    /// omits this input kind. An unknown model leaves the decision to the
    /// endpoint instead of rejecting a request it may accept.
    pub fn accepts_input(&self, kind: InputKind) -> Option<bool> {
        super::opencode_catalog::accepts(&self.id, kind.key())
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedProvider {
    pub provider: Provider,
    pub model: ModelConfig,
}

impl ResolvedProvider {
    pub fn sdk_usage_format(&self) -> crate::request_usage::SdkUsageFormat {
        use crate::request_usage::SdkUsageFormat;
        match self.provider.api_format {
            ApiFormat::Anthropic => SdkUsageFormat::Anthropic,
            ApiFormat::OpenAI if super::provider_runtime::responses_api(self) => {
                SdkUsageFormat::Responses
            }
            ApiFormat::OpenAI => SdkUsageFormat::Chat,
        }
    }

    /// A native adapter can choose the endpoint, protocol or signing region
    /// from the model (including Bedrock ARNs). Keep that selector with the
    /// transport when deciding whether an earlier runtime can keep sending.
    pub(crate) fn same_binding(&self, other: &Self) -> bool {
        self.provider.same_transport(&other.provider)
            && (self.provider.builtin_id.is_none()
                || (self.model.id == other.model.id && self.model.api == other.model.api))
    }
}

impl Provider {
    /// The child must use the selected transport even when its process was
    /// started with a different endpoint in the environment.
    pub fn child_transport_arguments(&self) -> Vec<String> {
        let mut args = vec![
            "--base-url".into(),
            self.base_url.clone(),
            "--api-format".into(),
            match self.api_format {
                ApiFormat::Anthropic => "anthropic",
                ApiFormat::OpenAI => "openai",
            }
            .into(),
        ];
        if let Some(builtin) = &self.builtin_id {
            args.extend(["--bound-builtin".into(), builtin.clone()]);
        }
        args
    }

    pub fn same_transport(&self, other: &Self) -> bool {
        self.id == other.id
            && self.base_url == other.base_url
            && self.api_key == other.api_key
            && self.api_format == other.api_format
            && self.builtin_id == other.builtin_id
    }
}

#[derive(Debug, Clone)]
struct ProviderCacheEntry {
    pub provider: Provider,
    pub model: ModelConfig,
    pub cached_at: Instant,
}

#[derive(Debug)]
pub struct ProviderManager {
    pub binding: super::session_binding::SessionBinding,
    providers: Vec<Provider>,
    config_path: PathBuf,
    resolve_cache: Mutex<HashMap<String, ProviderCacheEntry>>,
    cache_ttl: Duration,
    request_timeout: Duration,
    max_retries: u32,
}

impl ProviderManager {
    pub fn new(config_path: PathBuf) -> Self {
        let mut manager = Self {
            binding: Default::default(),
            providers: Vec::new(),
            config_path,
            resolve_cache: Mutex::new(HashMap::new()),
            cache_ttl: Duration::from_secs(300),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_retries: MAX_RETRIES,
        };
        manager.load();
        manager
    }

    pub fn from_providers(providers: Vec<Provider>, config_path: PathBuf) -> Self {
        let manager = Self::in_memory(providers, config_path);
        if let Err(e) = manager.save() {
            tracing::error!(module = "ProviderManager", "Failed to save synced providers: {}", e);
        }
        manager
    }

    /// Runtime credentials and CLI overrides must never be written to disk.
    pub fn in_memory(providers: Vec<Provider>, config_path: PathBuf) -> Self {
        Self {
            binding: Default::default(),
            providers,
            config_path,
            resolve_cache: Mutex::new(HashMap::new()),
            cache_ttl: Duration::from_secs(300),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_retries: MAX_RETRIES,
        }
    }

    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    pub fn with_max_retries(mut self, retries: u32) -> Self {
        self.max_retries = retries;
        self
    }

    pub fn config_path(&self) -> &PathBuf {
        &self.config_path
    }

    pub fn get_request_timeout(&self) -> Duration {
        self.request_timeout
    }

    pub fn load(&mut self) {
        if self.config_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&self.config_path) {
                if let Ok(mut providers) = serde_json::from_str::<Vec<Provider>>(&content) {
                    for provider in &mut providers {
                        for model in &mut provider.models {
                            normalize_model_vision(model);
                        }
                    }
                    self.providers = providers;
                    self.invalidate_cache();
                    tracing::info!(module = "ProviderManager", "Loaded {} providers from {}", self.providers.len(), self.config_path.display());
                }
            }
        }
    }

    pub fn save(&self) -> Result<(), anyhow::Error> {
        if let Some(parent) = self.config_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = serde_json::to_string_pretty(&self.providers)?;
        std::fs::write(&self.config_path, content)?;
        Ok(())
    }

    fn invalidate_cache(&mut self) {
        self.resolve_cache.get_mut().clear();
        tracing::info!(module = "ProviderManager", "Resolve cache invalidated (sync)");
    }

    pub async fn invalidate_cache_async(&self) {
        let mut guard = self.resolve_cache.lock().await;
        guard.clear();
        tracing::info!(module = "ProviderManager", "Resolve cache invalidated");
    }

    pub async fn resolve_provider(&self, model_id: &str) -> Option<ResolvedProvider> {
        if let Some(state) = self.binding.read() {
            if model_id == state.model {
                return self.binding.resolve_in(&state, None);
            }
            if let Some(selector) = model_id.split_once("::") {
                return self.binding.resolve_in(&state, Some(selector));
            }
            let resolved = Self::resolve_bare(&state.providers, model_id)?;
            // Bind aliases to the resolved model and keep a virtual context override.
            let mut selector = resolved.model.id.clone();
            if one_million_context_base(model_id).is_some() && one_million_context_base(&selector).is_none() {
                selector.push_str("[1m]");
            }
            return self.binding.resolve_in(&state, Some((&resolved.provider.id, &selector)));
        }
        let now = Instant::now();

        {
            let cache = self.resolve_cache.lock().await;
            if let Some(entry) = cache.get(model_id) {
                if now.duration_since(entry.cached_at) < self.cache_ttl {
                    tracing::info!(
                        module = "ProviderManager",
                        "Cache hit for \"{}\" (age: {:.1}s)",
                        model_id,
                        now.duration_since(entry.cached_at).as_secs_f64()
                    );
                    return Some(ResolvedProvider {
                        provider: entry.provider.clone(),
                        model: entry.model.clone(),
                    });
                }
            }
        }

        tracing::info!(module = "ProviderManager", "Cache miss for \"{}\", resolving...", model_id);
        let result = self.resolve_provider_internal(model_id);

        if let Some(ref resolved) = result {
            let mut cache = self.resolve_cache.lock().await;
            cache.insert(
                model_id.to_string(),
                ProviderCacheEntry {
                    provider: resolved.provider.clone(),
                    model: resolved.model.clone(),
                    cached_at: Instant::now(),
                },
            );
        }

        result
    }

    pub fn resolve_selected(&self, provider_id: &str, model_id: &str) -> Option<ResolvedProvider> {
        if let Some(state) = self.binding.read() {
            let selector = (provider_id, model_id);
            let pinned = (selector != (state.provider_id.as_str(), state.model.as_str())).then_some(selector);
            return self.binding.resolve_in(&state, pinned);
        }
        let provider = self.providers.iter().find(|p| p.id == provider_id && p.enabled)?;
        let model = resolve_model_selection(&provider.models,model_id)?;
        Some(ResolvedProvider { provider: provider.clone(), model })
    }

    fn resolve_provider_internal(&self, model_id: &str) -> Option<ResolvedProvider> {
        if let Some((provider, model)) = model_id.split_once("::") { return self.resolve_selected(provider, model); }
        Self::resolve_bare(&self.list_providers(), model_id)
    }

    fn resolve_bare(providers: &[Provider], model_id: &str) -> Option<ResolvedProvider> {
        let mut first_match: Option<ResolvedProvider> = None;
        
        let aliases: std::collections::HashMap<&str, Vec<&str>> = [
            ("deepseek-v4-pro", vec!["deepseek-chat"]),
            ("deepseek-v4-flash", vec!["deepseek-reasoner"]),
        ].iter().cloned().collect();
        
        let mut ids_to_try = vec![model_id];
        if let Some(alias_list) = aliases.get(model_id) {
            ids_to_try.extend(alias_list.iter().copied());
        }
        for (canonical, alias_list) in &aliases {
            if alias_list.contains(&model_id) {
                ids_to_try.push(canonical);
            }
        }
        
        for try_id in &ids_to_try {
            for provider in providers {
                if !provider.enabled {
                    continue;
                }
                
                for model in &provider.models {
                    if model.id == *try_id && model.enabled {
                        if first_match.is_none() {
                            first_match = Some(ResolvedProvider {
                                provider: provider.clone(),
                                model: model.clone().with_context_default(),
                            });
                        } else {
                            return None;
                        }
                        break;
                    }
                }
                
            }
            if first_match.is_some() {
                break;
            }
        }

        if let Some(resolved) = &first_match {
            tracing::info!(
                module = "ProviderManager",
                "Resolved \"{}\" → \"{}\" ({})",
                model_id, resolved.provider.name, resolved.provider.base_url
            );
        } else {
            tracing::warn!(module = "ProviderManager", "No provider found for \"{}\"", model_id);
        }

        if first_match.is_none() {
            if let Some(base)=one_million_context_base(model_id) {
                return Self::resolve_bare(providers, base).map(|mut resolved|{resolved.model.context_window=Some(1_000_000);resolved});
            }
        }
        first_match
    }

    pub async fn execute_with_retry<F, Fut, T>(&self, operation: F) -> Result<T>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let mut last_error = None;
        
        for attempt in 0..self.max_retries {
            let result = timeout(self.request_timeout, operation()).await;
            
            match result {
                Ok(Ok(value)) => return Ok(value),
                Ok(Err(e)) => {
                    tracing::warn!(
                        module = "ProviderManager",
                        "Request failed (attempt {}/{}): {}",
                        attempt + 1,
                        self.max_retries,
                        e
                    );
                    last_error = Some(e);
                }
                Err(_) => {
                    tracing::warn!(
                        module = "ProviderManager",
                        "Request timeout after {}s (attempt {}/{})",
                        self.request_timeout.as_secs(),
                        attempt + 1,
                        self.max_retries,
                    );
                    last_error = Some(anyhow!("Request timed out"));
                }
            }

            if attempt < self.max_retries - 1 {
                let delay = RETRY_BASE_DELAY * 2u32.pow(attempt);
                tracing::info!(
                    module = "ProviderManager",
                    "Retrying in {:.1}s...",
                    delay.as_secs_f64()
                );
                tokio::time::sleep(delay).await;
            }
        }

        Err(last_error.unwrap_or_else(|| anyhow!("All retries exhausted")))
    }

    pub fn normalize_base_url(url: &str) -> String {
        let clean = url.trim_end_matches('/');
        let clean = clean
            .strip_suffix("/chat/completions")
            .or_else(|| clean.strip_suffix("/messages"))
            .or_else(|| clean.strip_suffix("/anthropic"))
            .or_else(|| clean.strip_suffix("/v1"))
            .unwrap_or(clean);
        clean.trim_end_matches('/').strip_suffix("/v1").unwrap_or(clean.trim_end_matches('/')).to_string()
    }

    pub fn list_providers(&self) -> std::borrow::Cow<'_, [Provider]> {
        match self.binding.read() {
            Some(binding) => std::borrow::Cow::Owned(binding.providers.clone()),
            None => std::borrow::Cow::Borrowed(&self.providers),
        }
    }

    pub fn set_model_fast(&mut self, provider_id: &str, model_id: &str, enabled: bool) -> Result<()> {
        let mut snapshot = self.binding.read().map(|s| (*s).clone());
        let catalog = snapshot.as_mut().map(|s| &mut s.providers).unwrap_or(&mut self.providers);
        let provider = catalog.iter_mut().find(|p| p.id == provider_id).ok_or_else(|| anyhow!("Provider not found"))?;
        let selected=resolve_model_selection(&provider.models,model_id).ok_or_else(||anyhow!("Model not found"))?;
        let model = provider.models.iter_mut().find(|m| m.id == selected.id).ok_or_else(|| anyhow!("Model not found"))?;
        model.fast = enabled;
        if let Some(snapshot) = snapshot { self.binding.install(snapshot)?; }
        // resolve_selected reads the live provider list; discard other cached resolutions.
        self.invalidate_cache();
        Ok(())
    }

    pub fn update_provider(&mut self, id: &str, provider: Provider) {
        if let Some(idx) = self.providers.iter().position(|p| p.id == id) {
            self.providers[idx] = provider;
            tracing::info!(module = "ProviderManager", "Updated provider: {}", id);
        } else {
            self.providers.push(provider);
            tracing::info!(module = "ProviderManager", "Added new provider: {}", id);
        }
        self.invalidate_cache();
        if let Err(e) = self.save() {
            tracing::error!(module = "ProviderManager", "Failed to save providers: {}", e);
        } else {
            tracing::info!(module = "ProviderManager", "Providers saved successfully to {}", self.config_path.display());
        }
    }

    pub fn delete_provider(&mut self, id: &str) {
        self.providers.retain(|p| p.id != id);
        tracing::info!(module = "ProviderManager", "Deleted provider: {}", id);
        self.invalidate_cache();
        if let Err(e) = self.save() {
            tracing::error!(module = "ProviderManager", "Failed to save providers after deletion: {}", e);
        } else {
            tracing::info!(module = "ProviderManager", "Providers saved successfully after deletion");
        }
    }

    pub async fn get_cache_stats(&self) -> HashMap<String, String> {
        let cache = self.resolve_cache.lock().await;
        let mut stats = HashMap::new();
        stats.insert("cache_size".to_string(), cache.len().to_string());
        stats.insert(
            "cache_ttl".to_string(),
            format!("{}s", self.cache_ttl.as_secs()),
        );
        stats
    }
}

#[cfg(test)]
mod provider_selection_tests {
    use super::*;

    #[tokio::test]
    async fn provider_cache_rebinds_bare_and_qualified_models_on_update_reload_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let path =
            crate::data_layout::DataLayout::from_root(&dir.path()).config_file("providers.json");
        let mut provider: Provider = serde_json::from_value(serde_json::json!({
            "id":"p","name":"test","enabled":true,"api_format":"openai",
            "base_url":"http://127.0.0.1:1","api_key":"first",
            "models":[{"id":"m","name":"m","enabled":true,"supports_web_search":false}]
        }))
        .unwrap();
        let mut manager = ProviderManager::in_memory(vec![provider.clone()], path.clone());
        for change in ["initial", "endpoint", "key", "reload"] {
            match change {
                "endpoint" => {
                    provider.base_url = "http://127.0.0.1:2".into();
                    manager.update_provider("p", provider.clone());
                }
                "key" => {
                    provider.api_key = "second".into();
                    manager.update_provider("p", provider.clone());
                }
                "reload" => {
                    provider.api_key = "third".into();
                    std::fs::write(&path, serde_json::to_vec(&[&provider]).unwrap()).unwrap();
                    manager.load();
                }
                _ => {}
            }
            for selector in ["m", "p::m"] {
                let resolved = manager.resolve_provider(selector).await.unwrap();
                assert_eq!(resolved.provider.base_url, provider.base_url, "{change}");
                assert_eq!(resolved.provider.api_key, provider.api_key, "{change}");
            }
        }
        manager.delete_provider("p");
        assert!(manager.resolve_provider("m").await.is_none());
        assert!(manager.resolve_provider("p::m").await.is_none());
    }

    #[test]
    fn astra_context_defaults_apply_to_saved_models_and_preserve_overrides() {
        for configured in [None, Some(128_000)] {
            let provider: Provider = serde_json::from_value(serde_json::json!({"id":"p","name":"p","base_url":"http://localhost","api_key":"","api_format":"anthropic","enabled":true,"models":[{"id":"gpt-6-astra","name":"Astra","enabled":true,"supports_web_search":false,"context_window":configured}]})).unwrap();
            let manager = ProviderManager::in_memory(
                vec![provider],
                std::env::temp_dir().join("astra-context-fixture.json"),
            );
            let expected = configured.or(Some(256_000));
            assert_eq!(
                manager
                    .resolve_selected("p", "gpt-6-astra")
                    .unwrap()
                    .model
                    .context_window,
                expected
            );
            assert_eq!(
                manager
                    .resolve_provider_internal("gpt-6-astra")
                    .unwrap()
                    .model
                    .context_window,
                expected
            );
            assert_eq!(
                manager
                    .resolve_provider_internal("p::gpt-6-astra")
                    .unwrap()
                    .model
                    .context_window,
                expected
            );
            assert_eq!(manager.providers[0].models[0].context_window, configured);
            assert_eq!(
                manager
                    .resolve_selected("p", "gpt-6-astra[1m]")
                    .unwrap()
                    .model
                    .context_window,
                Some(1_000_000)
            );
        }
    }

    #[test]
    fn gpt_6_2_astra_defaults_to_258k_and_preserves_overrides() {
        for configured in [None, Some(128_000)] {
            let provider: Provider = serde_json::from_value(serde_json::json!({
                "id": "p",
                "name": "p",
                "base_url": "http://localhost",
                "api_key": "",
                "api_format": "openai",
                "enabled": true,
                "models": [{
                    "id": "gpt-6.2-astra",
                    "name": "GPT-6.2 Astra",
                    "enabled": true,
                    "supports_web_search": false,
                    "context_window": configured
                }]
            }))
            .unwrap();
            let manager = ProviderManager::in_memory(
                vec![provider],
                std::env::temp_dir().join("gpt-6-2-astra-context-fixture.json"),
            );
            let expected = configured.or(Some(258_000));
            assert_eq!(
                manager
                    .resolve_selected("p", "gpt-6.2-astra")
                    .unwrap()
                    .model
                    .context_window,
                expected
            );
            assert_eq!(
                manager
                    .resolve_selected("p", "gpt-6.2-astra[1m]")
                    .unwrap()
                    .model
                    .context_window,
                Some(1_000_000)
            );
        }
    }

    #[test]
    fn missing_model_limits_use_the_stored_opencode_catalogue() {
        for (configured, max_tokens, expected_max) in [
            (None, None, Some(32_000)),
            (Some(256_000), Some(4096), Some(4096)),
        ] {
            let provider: Provider = serde_json::from_value(serde_json::json!({
                "id":"p","name":"p","base_url":"http://localhost","api_key":"",
                "api_format":"openai","enabled":true,
                "models":[{"id":"kimi-k3.1-pro","name":"Kimi","enabled":true,
                    "max_tokens":max_tokens,"supports_web_search":false,
                    "context_window":configured}]
            }))
            .unwrap();
            let manager = ProviderManager::in_memory(
                vec![provider],
                std::env::temp_dir().join(format!("stored-limits-{}.json", uuid::Uuid::new_v4())),
            );
            let model = manager.resolve_selected("p", "kimi-k3.1-pro").unwrap().model;
            assert_eq!(model.context_window, configured.or(Some(1_048_576)));
            assert_eq!(model.max_tokens, expected_max);
            assert_eq!(model.supports_vision, Some(true));
        }
    }

    #[test]
    fn explicit_vision_setting_wins_over_the_stored_catalogue() {
        let provider: Provider = serde_json::from_value(serde_json::json!({
            "id":"p","name":"p","base_url":"http://localhost","api_key":"",
            "api_format":"openai","enabled":true,
            "models":[{"id":"kimi-k3.1-pro","name":"Kimi","enabled":true,
                "supports_vision":false,"supports_web_search":false}]
        }))
        .unwrap();
        let manager = ProviderManager::in_memory(
            vec![provider],
            std::env::temp_dir().join(format!("explicit-vision-{}.json", uuid::Uuid::new_v4())),
        );
        let model = manager.resolve_selected("p", "kimi-k3.1-pro").unwrap().model;
        assert_eq!(model.supports_vision, Some(false));
    }

    #[test]
    fn provider_selection_is_exact_and_rejects_ambiguity() {
        let make = |id: &str| serde_json::from_value::<Provider>(serde_json::json!({"id":id,"name":id,"base_url":"http://localhost","api_key":"","api_format":"openai","enabled":true,"models":[{"id":"same","name":"Same","enabled":true,"max_tokens":32000,"supports_vision":false,"supports_web_search":false}]})).unwrap();
        let mut manager = ProviderManager::new(std::env::temp_dir().join(format!("absent-{}",uuid::Uuid::new_v4())));
        manager.providers = vec![make("a"),make("b")];
        assert!(manager.resolve_provider_internal("same").is_none());
        assert_eq!(manager.resolve_selected("b","same").unwrap().provider.id,"b");
        manager.providers[1].enabled = false;
        assert!(manager.resolve_selected("b","same").is_none());
        assert_eq!(manager.resolve_provider_internal("same").unwrap().provider.id,"a");
    }

    #[test]
    fn context_suffix_resolves_base_preserving_exact_custom_ids(){
        let provider:Provider=serde_json::from_value(serde_json::json!({"id":"p","name":"p","base_url":"http://localhost","api_key":"","api_format":"openai","enabled":true,"models":[{"id":"deepseek-v4.1-flash","name":"Flash","enabled":true,"supports_vision":false,"supports_web_search":false,"context_window":128000}]})).unwrap();
        let mut manager=ProviderManager::in_memory(vec![provider],std::env::temp_dir().join("suffix-fixture.json"));
        for selection in ["deepseek-v4.1-flash[1m]","deepseek-v4.1-flash[1M]"]{
            let model=manager.resolve_selected("p",selection).unwrap().model;
            assert_eq!(model.id,"deepseek-v4.1-flash");assert_eq!(model.context_window,Some(1_000_000));
            assert_eq!(manager.resolve_provider_internal(&format!("p::{selection}")).unwrap().model.context_window,Some(1_000_000));
        }
        assert_eq!(manager.resolve_selected("p","deepseek-v4.1-flash").unwrap().model.context_window,Some(128000));
        for opaque in ["deepseek-v4.1-flash[2m]","deepseek-v4.1-flash[thinking]","deepseek-v4.1-flash[1m]-custom","[1m]"]{assert!(manager.resolve_selected("p",opaque).is_none());}
        let mut exact=manager.providers[0].models[0].clone();exact.id="deepseek-v4.1-flash[1m]".into();exact.context_window=Some(42);
        manager.providers[0].models.push(exact);
        let model=manager.resolve_selected("p","deepseek-v4.1-flash[1m]").unwrap().model;
        assert_eq!(model.id,"deepseek-v4.1-flash[1m]");assert_eq!(model.context_window,Some(42));
        manager.set_model_fast("p","deepseek-v4.1-flash[1M]",true).unwrap();
        assert!(manager.resolve_selected("p","deepseek-v4.1-flash").unwrap().model.fast);
    }

    #[test]
    fn vision_defaults_name_known_text_only_families() {
        for id in [
            "deepseek-v4-pro",
            "deepseek-chat",
            "deepseek-flash",
            "qwen3-coder",
            "kimi-k2-thinking",
            "glm-5",
            "gpt-oss-120b",
            "llama-3.3-70b-instruct",
            "o3-mini",
            "gpt-4",
            "codestral-latest",
            "minimax-m2.7",
        ] {
            assert!(!default_supports_vision(id), "{id} should be text only");
        }
        for id in [
            "claude-opus-4-8",
            "gpt-4o",
            "gpt-5.3-codex",
            "gemini-3.5-pro",
            "qwen3-vl-235b",
            "deepseek-vl2",
            "glm-4.5v",
            "minimax-vl-01",
            "some-new-model",
            "custom-vl-72b",
        ] {
            assert!(default_supports_vision(id), "{id} should accept images");
        }
    }

    #[test]
    fn the_catalog_keeps_new_multimodal_versions_on_image_input() {
        for id in [
            "deepseek-v4.1-flash",
            "kimi-k2.5",
            "kimi-k2.6",
            "kimi-k2.7-code",
            "moonshotai/Kimi-K3",
            "Qwen/Qwen3.5-9B",
            "Qwen/Qwen3.5-122B-A10B",
            "Qwen/Qwen3.6-27B",
            "Qwen/Qwen3.8-27B",
            "glm-5.3-flash",
            "glm-5.3-fast",
            "minimax-m3",
            "minimax-m3.1-flash",
            "mistral-large-latest",
            "mistral-large-3",
            "mistral/devstral-small-2",
            "mistral.magistral-small-2509",
            "mai-code-1.1-flash",
            "nvidia.nemotron-nano-12b-v2",
        ] {
            assert!(default_supports_vision(id), "{id} should accept images");
        }
    }

    #[test]
    fn vision_defaults_strip_the_context_suffix_and_gateway_prefix() {
        for id in [
            "deepseek-v4-pro[1M]",
            "deepseek-v4-flash[1M]",
            "deepseek-chat[1M]",
            "deepseek-v3.2[1M]",
            "my-proxy/deepseek-v4-pro",
            "my-proxy/deepseek-chat",
            "my-proxy/qwen3-coder",
            "deepseek-v3.1-terminus",
            "deepseek-v3.2-exp",
        ] {
            assert!(!default_supports_vision(id), "{id} should be text only");
        }
        for id in [
            "deepseek-v4.1-flash[1M]",
            "my-proxy/deepseek-v4.1-flash",
            "my-proxy/kimi-k2.5",
            "my-proxy/Qwen3.5-27B",
        ] {
            assert!(default_supports_vision(id), "{id} should accept images");
        }
    }

    #[test]
    fn no_catalog_model_with_image_input_is_classified_text_only() {
        // The catalog ships with the binary; a regression in lookup or fallback
        // must never silently route one of these models through OCR.
        let catalog: serde_json::Value =
            serde_json::from_str(include_str!("../../../../src/data/providerCatalog.json")).unwrap();
        let mut checked = 0;
        for provider in catalog["providers"].as_array().unwrap() {
            for model in provider["models"].as_array().into_iter().flatten() {
                let Some(id) = model["id"].as_str() else {
                    continue;
                };
                let accepts_images = model["inputTypes"]
                    .as_array()
                    .is_some_and(|types| types.iter().any(|kind| kind == "image"));
                if accepts_images {
                    assert!(default_supports_vision(id), "{id} must keep image input");
                    checked += 1;
                }
            }
        }
        assert!(
            checked > 500,
            "the embedded catalog should stay populated: {checked}"
        );
    }

    #[test]
    fn legacy_false_vision_is_repaired_only_for_unknown_models() {
        let model = |id: &str, vision: bool| {
            serde_json::from_value::<ModelConfig>(serde_json::json!({
                "id": id, "name": id, "enabled": true,
                "supports_vision": vision, "supports_web_search": false
            }))
            .unwrap()
        };
        let mut unknown = model("images-test", false);
        normalize_model_vision(&mut unknown);
        assert_eq!(unknown.supports_vision, Some(true));

        let mut text_only = model("deepseek-v4-pro", false);
        normalize_model_vision(&mut text_only);
        assert_eq!(text_only.supports_vision, Some(false));

        let mut explicit = model("claude-opus-4-8", false);
        normalize_model_vision(&mut explicit);
        assert_eq!(explicit.supports_vision, Some(true));
        assert!(explicit.supports_text);
    }

    #[test]
    fn loading_providers_repairs_stale_vision_flags() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("providers.json");
        std::fs::write(
            &path,
            r#"[{"id":"p","name":"p","base_url":"http://localhost","api_key":"","api_format":"openai","enabled":true,
                "models":[
                  {"id":"old-unknown-model","name":"Old","enabled":true,"supports_vision":false,"supports_web_search":false},
                  {"id":"deepseek-v4-pro","name":"DS","enabled":true,"supports_vision":false,"supports_web_search":false}
                ]}]"#,
        )
        .unwrap();
        let manager = ProviderManager::new(path);
        let models = &manager.providers[0].models;
        assert_eq!(models[0].supports_vision, Some(true));
        assert_eq!(models[1].supports_vision, Some(false));
    }
}
