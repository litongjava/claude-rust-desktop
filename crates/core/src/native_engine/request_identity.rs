//! Task-scoped conversation identity and stable IDs for retried model requests.
use super::provider_manager::ResolvedProvider;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};

tokio::task_local! { static TURN: TurnIdentity; }

#[derive(Clone)]
pub(crate) struct TurnIdentity {
    session: Option<String>,
    parent: Option<String>,
    turn: String,
    cache_scope: Option<String>,
}

impl TurnIdentity {
    pub(crate) fn new(session: Option<String>, parent: Option<String>) -> Self {
        let parent = parent.or_else(|| {
            TURN.try_with(|current| current.session.clone())
                .ok()
                .flatten()
        });
        Self {
            parent: parent.filter(|id| Some(id) != session.as_ref()),
            session,
            turn: uuid::Uuid::new_v4().to_string(),
            cache_scope: None,
        }
    }

    pub(crate) fn with_cache_scope(mut self, scope: Option<String>) -> Self {
        self.cache_scope = scope.filter(|value| !value.trim().is_empty());
        self
    }

    pub(crate) async fn scope<F: std::future::Future>(self, future: F) -> F::Output {
        TURN.scope(self, future).await
    }
}

pub(super) fn annotate(snapshot: &mut Value) {
    let _ = TURN.try_with(|identity| {
        snapshot["sessionId"] = json!(identity.session);
        snapshot["threadId"] = json!(identity.session);
        snapshot["parentSessionId"] = json!(identity.parent);
        snapshot["turnId"] = json!(identity.turn);
    });
}

/// Only OpenCode routes by session, so it is the only endpoint that receives a
/// conversation ID; every other provider sees request and turn IDs only.
pub(super) fn is_opencode(provider: &ResolvedProvider) -> bool {
    if provider
        .provider
        .builtin_id
        .as_deref()
        .is_some_and(|id| id == "opencode" || id == "opencode-go")
    {
        return true;
    }
    reqwest::Url::parse(provider.provider.base_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| host == "opencode.ai" || host.ends_with(".opencode.ai"))
}

/// Opaque routing key for provider prompt caches, stable across the requests
/// of one conversation (or across stateless role-scoped subagents such as
/// `web-fetch`). The raw session ID never leaves this module.
pub(super) fn prompt_cache_key(explicit: Option<&str>) -> Option<String> {
    use sha2::{Digest, Sha256};
    let scope = TURN
        .try_with(|identity| identity.cache_scope.clone())
        .ok()
        .flatten();
    let seed = scope
        .or_else(|| explicit.map(str::to_owned))
        .or_else(|| {
            TURN.try_with(|identity| identity.session.clone())
                .ok()
                .flatten()
        })?;
    let mut hash = Sha256::new();
    hash.update(b"dcl-prompt-cache-v1:");
    hash.update(seed.as_bytes());
    let digest = hash.finalize();
    Some(
        digest
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

pub(crate) struct RequestIdentity {
    headers: HeaderMap,
    attempt: AtomicU32,
}

impl RequestIdentity {
    pub(super) fn id(&self) -> &str {
        self.headers["x-request-id"].to_str().expect("generated request ID")
    }

    /// Identity for a normal model request. The session in the options is a
    /// fallback for auxiliary requests that run outside a turn scope.
    pub(super) fn from_options(
        capture: Option<&super::request_context::ContextCapture>,
        provider: &ResolvedProvider,
        options: &super::request_options::RequestOptions,
    ) -> Self {
        Self::build(
            capture,
            is_opencode(provider),
            &options.purpose,
            options.session_id.as_deref(),
            options
                .recording
                .as_ref()
                .and_then(|context| context.parent_session_id.as_deref()),
            options.model_request_id.as_deref(),
        )
    }

    #[cfg(test)]
    pub(super) fn new(
        capture: Option<&super::request_context::ContextCapture>,
        opencode: bool,
        purpose: &str,
    ) -> Self {
        Self::build(capture, opencode, purpose, None, None, None)
    }

    /// Identity for a model request that may run outside a turn scope, such as
    /// native compaction or provider search. A task-local turn still wins over
    /// the explicit values, matching requests made during a live turn.
    pub(crate) fn for_explicit(
        provider: &ResolvedProvider,
        purpose: &str,
        session: Option<&str>,
        parent: Option<&str>,
        request_id: Option<&str>,
    ) -> Self {
        Self::build(
            None,
            is_opencode(provider),
            purpose,
            session,
            parent,
            request_id,
        )
    }

    fn build(
        capture: Option<&super::request_context::ContextCapture>,
        opencode: bool,
        purpose: &str,
        explicit_session: Option<&str>,
        explicit_parent: Option<&str>,
        explicit_request_id: Option<&str>,
    ) -> Self {
        let mut headers = HeaderMap::new();
        let mut set = |name: &'static str, value: &str| {
            // Reject invalid external IDs without failing an otherwise valid request.
            if !value.is_empty() {
                if let Ok(value) = HeaderValue::from_str(value) {
                    headers.insert(name, value);
                }
            }
        };
        let cli = std::env::current_exe().ok().is_some_and(|path| {
            path.file_stem()
                .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("dcl"))
        });
        let app = if cli { "cli" } else { "desktop" };
        let origin = if cli { "dcl" } else { "deepseek-code" };
        set(
            "user-agent",
            &format!(
                "{origin}/{} ({app}; {}; {})",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        );
        set("x-app", app);
        set("originator", origin);
        set("x-dcl-runtime", "rust");
        set("x-dcl-os", std::env::consts::OS);
        set("x-dcl-arch", std::env::consts::ARCH);
        let request_id = capture
            .and_then(|c| c.event.as_ref())
            .and_then(|(_, snapshot)| snapshot["id"].as_str())
            .map(str::to_owned)
            .or_else(|| explicit_request_id.map(str::to_owned))
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        set("x-request-id", &request_id);
        set("x-client-request-id", &request_id);
        set("x-dcl-request-kind", &request_kind(purpose));
        let mut session = None;
        let mut parent = None;
        let mut turn = None;
        let _ = TURN.try_with(|identity| {
            session = identity.session.clone();
            parent = identity.parent.clone();
            turn = Some(identity.turn.clone());
        });
        // An explicit session is only a fallback: a live turn always owns the
        // request identity, even when awareness of the session differs.
        if session.is_none() {
            session = explicit_session.map(str::to_owned);
            parent = parent.or_else(|| explicit_parent.map(str::to_owned));
        }
        let parent = parent.filter(|id| Some(id) != session.as_ref());
        if let Some(current) = &session {
            set("x-dcl-session-id", current);
        }
        if let Some(parent) = &parent {
            set("x-parent-session-id", parent);
        }
        if let Some(turn) = &turn {
            set("x-dcl-turn-id", turn);
        }
        // OpenCode requires a routing session on every request, including
        // connection tests that run before a conversation exists.
        if opencode {
            set("x-opencode-session", session.as_deref().unwrap_or(&request_id));
        }
        Self {
            headers,
            attempt: AtomicU32::new(0),
        }
    }

    pub(crate) fn headers(&self) -> HeaderMap {
        let mut headers = self.headers.clone();
        headers.insert(
            "x-dcl-retry-count",
            HeaderValue::from(self.attempt.fetch_add(1, Ordering::Relaxed)),
        );
        headers
    }
}

/// Wire kind for the request. Conversation turns stay `turn`; a purpose with a
/// token-shaped name is forwarded so an operator can group auxiliary requests
/// without guessing. Anything else becomes `other` and is never sent verbatim.
fn request_kind(purpose: &str) -> String {
    match purpose.trim() {
        "" | "main" | "subagent" | "turn" => "turn".into(),
        purpose
            if !purpose.is_empty()
                && purpose.len() <= 32
                && purpose
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
        {
            purpose.replace('_', "-")
        }
        _ => "other".into(),
    }
}

#[cfg(test)]
#[path = "tests/request_identity_tests.rs"]
mod tests;
