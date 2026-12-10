//! Structured diagnostics for model requests that fail before, during or after
//! a response. Errors stay typed until this boundary; only sanitized text is
//! exposed to logs, events, session records and hosts.
use super::ErrorClass;
use serde_json::{json, Value};
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

/// A long provider message is useful only up to a point; never log a whole body.
const CAUSE_LIMIT: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStage {
    /// Failure before an HTTP request exists (provider/credential resolution).
    Setup,
    /// The TCP/TLS connection could not be established.
    Connect,
    /// The request was being written or a response was awaited.
    Send,
    /// The service answered with an HTTP error status.
    Response,
    /// The response body could not be transferred or decoded.
    Body,
    /// The streaming response started but did not complete.
    Stream,
}

impl RequestStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Connect => "connect",
            Self::Send => "send",
            Self::Response => "response",
            Self::Body => "body",
            Self::Stream => "stream",
        }
    }
}

impl fmt::Display for RequestStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Carries the request target URL through `anyhow::Error` chains without
/// altering `sanitized_chain` or breaking `ApiError` struct literals.
#[derive(Debug, Clone)]
pub(crate) struct RequestTargetUrl(pub reqwest::Url);

impl fmt::Display for RequestTargetUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&sanitize_url(&self.0))
    }
}

impl std::error::Error for RequestTargetUrl {}

/// Typed failure retained through the retry layer and the tool loop.
///
/// `source()` intentionally returns `None`: the raw transport chain may contain
/// a URL with query credentials or echoed provider text. `cause` is the only
/// text form, already sanitized and bounded.
#[derive(Debug, Clone)]
pub struct RequestFailure {
    stage: RequestStage,
    class: ErrorClass,
    status: Option<u16>,
    attempts: Option<u32>,
    content_started: Option<bool>,
    /// The body read failed with a reqwest timeout. Typed from the transport
    /// chain, never inferred from provider text or a generic timeout.
    stream_body_timeout: bool,
    /// The body read failed with a recoverable transport disconnect (e.g. TCP
    /// reset or unexpected EOF), typed from the reqwest/hyper/IO chain.
    stream_body_disconnect: bool,
    /// A decoder saw the provider's terminal marker before the body stopped.
    /// Independent of `stream_body_timeout` and of any no-replay disposition.
    terminal_marker: Option<bool>,
    cause: String,
    /// Validated correlation ID from the response, when one was provided.
    server_request_id: Option<String>,
    /// Sanitized `scheme://host[:port]` of the failed request endpoint, if known.
    target_url: Option<String>,
    /// Sanitized `scheme://host[:port]` of the proxy when the failure was a proxy error.
    proxy_url: Option<String>,
}

impl RequestFailure {
    /// Wrap a non-streaming request failure. `attempts` counts HTTP attempts
    /// made for this model request; retries are attempts minus one.
    pub fn from_error(error: &anyhow::Error, attempts: u32) -> Self {
        if let Some(existing) = find_in_chain::<Self>(error) {
            let mut existing = existing.clone();
            existing.attempts = Some(attempts);
            return existing;
        }
        let api = find_in_chain::<super::ApiError>(error);
        let (target_url, proxy_url) = endpoint_from_error(error);
        Self {
            stage: stage_of(error),
            class: super::classify_raw(error),
            status: status_of(error),
            attempts: Some(attempts),
            content_started: None,
            stream_body_timeout: false,
            stream_body_disconnect: false,
            terminal_marker: None,
            cause: sanitized_chain(error),
            server_request_id: api.and_then(|api| api.server_request_id.clone()),
            target_url,
            proxy_url,
        }
    }

    /// Wrap a failure observed while a response stream was being consumed.
    /// An existing structured failure keeps its stage: a connection reopened
    /// for a pre-content retry reports `send`, not `stream`.
    pub fn stream(
        error: &anyhow::Error,
        attempts: Option<u32>,
        status: Option<u16>,
        content_started: bool,
    ) -> Self {
        if let Some(existing) = find_in_chain::<Self>(error) {
            let mut existing = existing.clone();
            existing.attempts = existing.attempts.or(attempts);
            existing.status = existing.status.or(status);
            existing.content_started =
                Some(existing.content_started.unwrap_or(false) || content_started);
            existing.stream_body_timeout |= stream_body_timeout_in_chain(error);
            existing.stream_body_disconnect |= stream_body_disconnect_in_chain(error);
            return existing;
        }
        let api = find_in_chain::<super::ApiError>(error);
        let (target_url, proxy_url) = endpoint_from_error(error);
        Self {
            stage: RequestStage::Stream,
            class: super::classify_raw(error),
            status: status.or_else(|| status_of(error)),
            attempts,
            content_started: Some(content_started),
            stream_body_timeout: stream_body_timeout_in_chain(error),
            stream_body_disconnect: stream_body_disconnect_in_chain(error),
            terminal_marker: Some(false),
            cause: sanitized_chain(error),
            server_request_id: api.and_then(|api| api.server_request_id.clone()),
            target_url,
            proxy_url,
        }
    }

    /// A stream stalled mid-body without delivering any new bytes within the
    /// per-chunk idle timeout.
    pub fn stream_idle_timeout(
        idle: std::time::Duration,
        attempts: Option<u32>,
        status: Option<u16>,
        content_started: bool,
    ) -> Self {
        Self {
            stage: RequestStage::Stream,
            class: ErrorClass::Transient,
            status,
            attempts,
            content_started: Some(content_started),
            stream_body_timeout: true,
            stream_body_disconnect: false,
            terminal_marker: Some(false),
            cause: format!(
                "provider stream stalled for {}s without new bytes",
                idle.as_secs()
            ),
            server_request_id: None,
            target_url: None,
            proxy_url: None,
        }
    }

    /// A stream closed before any content or completion marker after bounded retries.
    pub fn stream_exhausted(attempts: u32, status: Option<u16>) -> Self {
        Self {
            stage: RequestStage::Stream,
            class: ErrorClass::Transient,
            status,
            attempts: Some(attempts),
            content_started: Some(false),
            stream_body_timeout: false,
            stream_body_disconnect: false,
            terminal_marker: None,
            cause: format!(
                "stream closed before any content or completion marker after {attempts} attempts"
            ),
            server_request_id: None,
            target_url: None,
            proxy_url: None,
        }
    }

    /// The stream stopped without a completion marker and without a transport
    /// error. `attempts` comes from the send layer, which knows how many HTTP
    /// requests were really made; `None` stays unknown instead of defaulting to 1.
    pub fn stream_incomplete(
        attempts: Option<u32>,
        status: Option<u16>,
        content_started: bool,
    ) -> Self {
        Self {
            stage: RequestStage::Stream,
            class: ErrorClass::Transient,
            status,
            attempts,
            content_started: Some(content_started),
            stream_body_timeout: false,
            stream_body_disconnect: false,
            terminal_marker: Some(false),
            cause: "provider stream closed without a completion marker".to_owned(),
            server_request_id: None,
            target_url: None,
            proxy_url: None,
        }
    }

    /// A provider-reported error delivered inside an otherwise successful
    /// response, such as an SSE `error` event. The event is remote data and is
    /// reduced to the shared vocabulary before it is stored.
    pub fn remote_event(
        value: &serde_json::Value,
        attempts: Option<u32>,
        status: Option<u16>,
        content_started: bool,
    ) -> Self {
        Self {
            stage: RequestStage::Stream,
            class: super::classify_remote_code(super::remote_error_code(value).as_deref()),
            status,
            attempts,
            content_started: Some(content_started),
            stream_body_timeout: false,
            stream_body_disconnect: false,
            terminal_marker: Some(false),
            cause: super::safe_remote_value(value),
            server_request_id: super::remote_event_request_id(value),
            target_url: None,
            proxy_url: None,
        }
    }

    /// Fill fields the trace layer could not know; reported values win.
    pub fn with_observation(mut self, attempts: Option<u32>, status: Option<u16>) -> Self {
        self.attempts = self.attempts.or(attempts);
        self.status = self.status.or(status);
        self
    }

    /// Attach sanitized target/proxy endpoints if not already present.
    pub(crate) fn with_endpoint(
        mut self,
        target_url: Option<String>,
        proxy_url: Option<String>,
    ) -> Self {
        if self.target_url.is_none() {
            self.target_url = target_url;
        }
        if self.proxy_url.is_none() {
            self.proxy_url = proxy_url;
        }
        self
    }

    /// A shared attempt budget was already spent before this layer could send.
    /// Earlier attempts failed, so `send` describes the exchange that stopped.
    pub fn budget_exhausted(attempts: u32) -> Self {
        Self {
            stage: RequestStage::Send,
            class: ErrorClass::Permanent,
            status: None,
            attempts: Some(attempts),
            content_started: None,
            stream_body_timeout: false,
            stream_body_disconnect: false,
            terminal_marker: None,
            cause: format!("model request attempt budget exhausted after {attempts} attempts"),
            server_request_id: None,
            target_url: None,
            proxy_url: None,
        }
    }

    pub fn stage(&self) -> RequestStage {
        self.stage
    }

    pub fn class(&self) -> ErrorClass {
        self.class
    }

    pub fn status(&self) -> Option<u16> {
        self.status
    }

    pub fn attempts(&self) -> Option<u32> {
        self.attempts
    }

    pub fn retries(&self) -> Option<u32> {
        self.attempts.map(|attempts| attempts.saturating_sub(1))
    }

    pub fn content_started(&self) -> Option<bool> {
        self.content_started
    }

    /// The response body read failed with a reqwest timeout.
    ///
    /// A header or connect timeout, a provider event, a plain EOF and a parser
    /// error do not qualify, and neither does provider text that merely says
    /// "timeout": only the transport chain sets this fact.
    pub fn is_stream_body_timeout(&self) -> bool {
        self.stage == RequestStage::Stream && self.stream_body_timeout
    }

    /// The response body read failed with a recoverable transport disconnect
    /// (e.g. connection reset or unexpected EOF when a proxy/connection drops).
    pub fn is_stream_body_disconnect(&self) -> bool {
        self.stage == RequestStage::Stream && self.stream_body_disconnect
    }

    /// Whether the decoder observed the provider's terminal marker before the
    /// body stopped. `None` means the failure carries no stream observation;
    /// this bit is never implied by a no-replay disposition.
    pub fn terminal_marker_observed(&self) -> Option<bool> {
        self.terminal_marker
    }

    /// Attach the decoder's terminal observation. The fact can only be raised,
    /// so wrapping a failure that already recorded one cannot erase it.
    pub(crate) fn with_terminal_marker(mut self, observed: bool) -> Self {
        self.terminal_marker = Some(self.terminal_marker.unwrap_or(false) || observed);
        self
    }

    pub fn server_request_id(&self) -> Option<&str> {
        self.server_request_id.as_deref()
    }

    pub fn target_url(&self) -> Option<&str> {
        self.target_url.as_deref()
    }

    pub fn proxy_url(&self) -> Option<&str> {
        self.proxy_url.as_deref()
    }

    pub fn cause(&self) -> &str {
        &self.cause
    }

    /// Bounded, machine-parseable single line. `Model API error {status}:` keeps
    /// the established meaning of provider status errors; the trailing bracket
    /// always carries the stage, class, status, attempts and stream boundary.
    pub fn diagnostic(&self) -> String {
        let http = self
            .status
            .map(|status| status.to_string())
            .unwrap_or_else(|| "unknown".to_owned());
        let attempts = self
            .attempts
            .map(|attempts| attempts.to_string())
            .unwrap_or_else(|| "unknown".to_owned());
        let retries = self
            .retries()
            .map(|retries| retries.to_string())
            .unwrap_or_else(|| "unknown".to_owned());
        let content = self
            .content_started
            .map(|started| started.to_string())
            .unwrap_or_else(|| "unknown".to_owned());
        let metadata = format!(
            "[stage={}; class={}; http={}; attempts={}; retries={}; content_started={}]",
            self.stage.as_str(),
            self.class.as_str(),
            http,
            attempts,
            retries,
            content
        );
        match self.status {
            // Only a real error status reads as `Model API error`; a 200 here means
            // the handshake succeeded and the stream itself ended early.
            Some(status) if status >= 400 => {
                // The cause chain already starts with the provider status; keep
                // one copy so the line reads as a single statement.
                let prefix = format!("Model API error {status}: ");
                let cause = self.cause.strip_prefix(&prefix).unwrap_or(&self.cause);
                format!("Model API error {status}: {cause}{metadata}")
            }
            _ => format!("Model request failed: {}{metadata}", self.cause),
        }
    }

    pub fn as_json(&self) -> Value {
        json!({
            "stage": self.stage.as_str(),
            "class": self.class.as_str(),
            "http": self.status,
            "attempts": self.attempts,
            "retries": self.retries(),
            "contentStarted": self.content_started,
            "cause": self.cause,
            "serverRequestId": self.server_request_id,
            "targetUrl": self.target_url,
            "proxyUrl": self.proxy_url,
        })
    }
}

impl fmt::Display for RequestFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.diagnostic())
    }
}

impl std::error::Error for RequestFailure {}

/// Fields parsed from a diagnostic produced by [`RequestFailure::diagnostic`].
/// Hosts use this instead of matching transport phrases in provider text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureSummary {
    pub stage: String,
    pub class: String,
    pub http: Option<u16>,
    pub attempts: Option<u32>,
    pub retries: Option<u32>,
    pub content_started: Option<bool>,
}

/// Parse the trailing metadata bracket of a host-generated diagnostic.
///
/// Only the last bracket is considered and it must terminate the string, so a
/// provider body cannot fabricate retry information in the middle of a message.
pub fn parse_failure_summary(text: &str) -> Option<FailureSummary> {
    let start = text.rfind("[stage=")?;
    let rest = &text[start..];
    let close = rest.find(']')?;
    let marker = &rest[..=close];
    // The CLI appends "(session <id>)"; nothing else may follow the metadata,
    // so a provider body cannot append a second, fabricated bracket.
    let trailing = rest[close + 1..].trim();
    if !trailing.is_empty()
        && !(trailing.starts_with("(session ")
            && trailing.ends_with(')')
            && !trailing[9..trailing.len() - 1].contains(')'))
    {
        return None;
    }
    let prefix = &text[..start];
    if !prefix.contains("Model request failed") && !prefix.contains("Model API error ") {
        return None;
    }
    let mut stage = None;
    let mut class = None;
    let mut http = None;
    let mut attempts = None;
    let mut retries = None;
    let mut content_started = None;
    for field in marker[1..marker.len() - 1].split(';') {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key.trim() {
            "stage" => stage = Some(value.trim().to_owned()),
            "class" => class = Some(value.trim().to_owned()),
            "http" => http = value.trim().parse::<u16>().ok(),
            "attempts" => attempts = value.trim().parse::<u32>().ok(),
            "retries" => retries = value.trim().parse::<u32>().ok(),
            "content_started" => {
                content_started = match value.trim() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                }
            }
            _ => {}
        }
    }
    Some(FailureSummary {
        stage: stage.filter(|stage| !stage.is_empty())?,
        class: class.filter(|class| !class.is_empty())?,
        http,
        attempts,
        retries,
        content_started,
    })
}

/// Find the outermost structured failure anywhere in an error chain.
pub fn find_failure(error: &anyhow::Error) -> Option<&RequestFailure> {
    find_in_chain::<RequestFailure>(error)
}

pub(crate) fn find_in_chain<T: std::error::Error + 'static>(error: &anyhow::Error) -> Option<&T> {
    error.chain().find_map(|cause| cause.downcast_ref::<T>())
}

fn stage_of(error: &anyhow::Error) -> RequestStage {
    if find_in_chain::<super::ApiError>(error).is_some() {
        return RequestStage::Response;
    }
    let Some(http) = find_in_chain::<reqwest::Error>(error) else {
        return RequestStage::Setup;
    };
    if http.is_connect() {
        RequestStage::Connect
    } else if http.is_body() || http.is_decode() {
        RequestStage::Body
    } else {
        RequestStage::Send
    }
}

fn status_of(error: &anyhow::Error) -> Option<u16> {
    find_in_chain::<super::ApiError>(error)
        .map(|api| api.status)
        .or_else(|| {
            find_in_chain::<reqwest::Error>(error)
                .and_then(reqwest::Error::status)
                .map(|status| status.as_u16())
        })
}

/// A read of the response body itself timed out. `is_body()` separates this
/// from a header or connect timeout, which carries the same `is_timeout()` bit.
fn stream_body_timeout_in_chain(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|http| http.is_timeout() && http.is_body())
    })
}

/// A read of the response body failed with a recoverable transport disconnect
/// (e.g. TCP reset, broken pipe, unexpected EOF, or incomplete hyper body).
fn stream_body_disconnect_in_chain(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<IncompleteStream>()
            || cause.downcast_ref::<reqwest::Error>().is_some_and(|http| {
                (http.is_body() || http.is_decode())
                    && !http.is_timeout()
                    && super::source_is_recoverable(http)
            })
    })
}

/// The provider closed a streamed response body normally but before its
/// completion marker. Nothing was refused: the connection ended early, as a
/// reset would, so it is the same recoverable disconnect.
#[derive(Debug, Clone, Copy)]
pub struct IncompleteStream(pub &'static str);

impl std::fmt::Display for IncompleteStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for IncompleteStream {}

/// Join every cause into one sanitized line, dropping duplicate context.
pub fn sanitized_chain(error: &anyhow::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    for cause in error.chain() {
        if cause.downcast_ref::<RequestTargetUrl>().is_some() {
            continue;
        }
        // `ApiError.message` is remote text. Sanitizing its Display text is not
        // enough: a server can echo the request body, which no credential rule
        // matches, so the message itself goes through the remote-text policy.
        let text = match cause.downcast_ref::<super::ApiError>() {
            Some(api) => sanitize_remote_text(&api.message),
            None => sanitize_message(&cause.to_string()),
        };
        let text = text.trim().to_owned();
        if text.is_empty() || parts.last().is_some_and(|last| last == &text) {
            continue;
        }
        parts.push(text);
    }
    bound(parts.join(" -> "))
}

/// Remove credentials, URL queries and control characters from one message.
///
/// Header redaction happens first, while line breaks still delimit a header
/// value. Flattening control characters first would merge every following
/// header value into the first one and let the rest of a multi-value header
/// survive, so the order here is part of the guarantee.
pub fn sanitize_message(text: &str) -> String {
    let text = redact_header_lines(text);
    let text = flatten_controls(&text);
    let text = redact_inline_headers(&text);
    let text = scrub_urls(&text);
    let text = crate::services::feedback::redact(&text, &[]);
    bound(text.trim().to_owned())
}

/// Remote text that must never be trusted as-is: server error messages can echo
/// the request that produced them. Returns a conservative note instead.
pub fn sanitize_remote_text(text: &str) -> String {
    let sanitized = sanitize_message(text);
    if carries_request_structure(&sanitized) {
        return "remote details omitted because they appear to echo the request".to_owned();
    }
    sanitized
}

/// A server can quote the request it rejected inside any error field. Free text
/// cannot be proven free of such an echo, so any JSON structure — an object, an
/// array, or a quoted key followed by a colon with any spacing — is refused
/// outright. Keyword lists miss variants such as `"input" : "..."` and would
/// keep leaking; structure is what an echoed payload always carries.
fn carries_request_structure(text: &str) -> bool {
    static KEY: OnceLock<regex::Regex> = OnceLock::new();
    // Redaction placeholders are literal brackets and must not read as JSON.
    let text = text.replace("[REDACTED]", "");
    if text.contains('{') || text.contains('}') || text.contains('[') || text.contains(']') {
        return true;
    }
    KEY.get_or_init(|| {
        regex::Regex::new(r#"["'][A-Za-z_][A-Za-z0-9_.-]*["']\s*:"#)
            .expect("constant JSON key pattern")
    })
    .is_match(&text)
}

fn flatten_controls(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// Byte-for-byte replacement is only safe for delimiters, not for values.
fn redact_header_lines(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            let body = line.strip_suffix('\r').unwrap_or(line);
            if header_name(body).is_some_and(|name| is_sensitive_header(&name)) {
                "[REDACTED]".to_owned()
            } else {
                body.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn header_name(line: &str) -> Option<String> {
    let (name, _) = line.trim_start().split_once(':')?;
    let name = name.trim().trim_matches('"').to_ascii_lowercase();
    (!name.is_empty() && name.len() <= 40).then_some(name)
}

/// Every header whose value is a credential or identifies the caller.
fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name,
        "cookie"
            | "set-cookie"
            | "authorization"
            | "proxy-authorization"
            | "proxy-authenticate"
            | "x-api-key"
            | "api-key"
    )
}

/// A cookie value may contain `;` and an Authorization value may contain a
/// scheme plus spaces, so the whole value goes, not just its first token.
fn redact_inline_headers(text: &str) -> String {
    static QUOTED: OnceLock<regex::Regex> = OnceLock::new();
    static REST: OnceLock<regex::Regex> = OnceLock::new();
    let quoted = QUOTED.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)\b(?:set-cookie|cookie|proxy-authorization|authorization|x-api-key)\s*["']?\s*[:=]\s*"[^"]*""#,
        )
        .expect("constant header pattern")
    });
    let rest = REST.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:set-cookie|cookie|proxy-authorization|authorization|x-api-key)\s*[^:\r\n]{0,20}[:=]\s*[^\r\n]*",
        )
        .expect("constant header pattern")
    });
    let text = quoted.replace_all(text, "[REDACTED]").into_owned();
    rest.replace_all(&text, "[REDACTED]").into_owned()
}

/// Keep only scheme, host and port: userinfo, paths and queries can carry credentials.
pub(crate) fn sanitize_url(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or("[redacted-host]");
    match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    }
}

fn sanitize_url_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed)
        .or_else(|_| reqwest::Url::parse(&format!("http://{trimmed}")))
        .ok()?;
    parsed.host_str()?;
    Some(sanitize_url(&parsed))
}

fn urls_in_chain(error: &anyhow::Error) -> Vec<reqwest::Url> {
    static URL: OnceLock<regex::Regex> = OnceLock::new();
    let pattern = URL.get_or_init(|| {
        regex::Regex::new(r#"(?i)(?:https?|socks5h?|socks4a?)://[^\s)\]}>\"'<,]+"#)
            .expect("constant URL pattern")
    });
    let mut urls = Vec::new();
    for cause in error.chain() {
        if cause.downcast_ref::<RequestTargetUrl>().is_some()
            || cause.downcast_ref::<super::ApiError>().is_some()
        {
            continue;
        }
        let text = cause.to_string();
        for capture in pattern.find_iter(&text) {
            if let Ok(url) = reqwest::Url::parse(capture.as_str()) {
                urls.push(url);
            }
        }
    }
    urls
}

fn host_matches_no_proxy(url: &reqwest::Url, no_proxy: &str) -> bool {
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    let port = url.port_or_known_default();
    for raw_entry in no_proxy.split(',') {
        let entry = raw_entry.trim().to_ascii_lowercase();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        let (entry_host, entry_port) = match entry.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p.parse::<u16>().ok()),
            _ => (entry.as_str(), None),
        };
        if entry_port.is_some() && entry_port != port {
            continue;
        }
        let trimmed = entry_host.trim_start_matches('.');
        if host == trimmed || host.ends_with(&format!(".{trimmed}")) {
            return true;
        }
    }
    false
}

fn env_var_nonempty(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
}

fn resolve_env_proxy(target: &reqwest::Url) -> Option<String> {
    if let Some(no_proxy) = env_var_nonempty(&["NO_PROXY", "no_proxy"]) {
        if host_matches_no_proxy(target, &no_proxy) {
            return None;
        }
    }
    let vars: &[&str] = match target.scheme() {
        "https" => &["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"],
        "http" => &["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"],
        _ => &["ALL_PROXY", "all_proxy"],
    };
    let raw = env_var_nonempty(vars)?;
    sanitize_url_str(&raw)
}

fn resolve_any_env_proxy() -> Option<String> {
    let raw = env_var_nonempty(&[
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ])?;
    sanitize_url_str(&raw)
}

fn chain_mentions_proxy(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        if cause.downcast_ref::<super::ApiError>().is_some() {
            return false;
        }
        let lower = cause.to_string().to_ascii_lowercase();
        lower.contains("proxy")
            || lower.contains("unsuccessful tunnel")
            || lower.contains("tunnel")
            || lower.contains("socks")
    })
}

fn endpoint_from_error(error: &anyhow::Error) -> (Option<String>, Option<String>) {
    if let Some(existing) = find_in_chain::<RequestFailure>(error) {
        return (existing.target_url.clone(), existing.proxy_url.clone());
    }
    let parsed_target = find_in_chain::<RequestTargetUrl>(error)
        .map(|target| target.0.clone())
        .or_else(|| {
            find_in_chain::<reqwest::Error>(error)
                .and_then(reqwest::Error::url)
                .cloned()
        });
    let chain_urls = urls_in_chain(error);
    let parsed_target = parsed_target.or_else(|| chain_urls.first().cloned());
    let target_url = parsed_target.as_ref().map(sanitize_url);

    let env_proxy = parsed_target
        .as_ref()
        .and_then(resolve_env_proxy);
    let is_connect_or_send_timeout = find_in_chain::<reqwest::Error>(error)
        .is_some_and(|http| http.is_connect() || (http.is_timeout() && !http.is_body()));
    let proxy_indicated = status_of(error) == Some(407)
        || chain_mentions_proxy(error)
        || (is_connect_or_send_timeout && env_proxy.is_some());

    let proxy_url = if proxy_indicated {
        chain_urls
            .iter()
            .map(sanitize_url)
            .find(|candidate| target_url.as_deref() != Some(candidate.as_str()))
            .or(env_proxy)
            .or_else(resolve_any_env_proxy)
    } else {
        None
    };

    (target_url, proxy_url)
}

fn scrub_urls(text: &str) -> String {
    static URL: OnceLock<regex::Regex> = OnceLock::new();
    let pattern = URL.get_or_init(|| {
        regex::Regex::new(r#"(?i)https?://[^\s)\]}>\"'<,]+"#).expect("constant URL pattern")
    });
    pattern
        .replace_all(text, |captures: &regex::Captures<'_>| {
            // Keep only scheme, host and port: paths and queries can carry tokens.
            let raw = captures
                .get(0)
                .map(|value| value.as_str())
                .unwrap_or_default();
            match reqwest::Url::parse(raw) {
                Ok(url) => {
                    let host = url.host_str().unwrap_or("[redacted-host]");
                    match url.port() {
                        Some(port) => format!("{}://{host}:{port}", url.scheme()),
                        None => format!("{}://{host}", url.scheme()),
                    }
                }
                Err(_) => "[redacted-url]".to_owned(),
            }
        })
        .into_owned()
}

fn bound(text: String) -> String {
    if text.chars().count() <= CAUSE_LIMIT {
        return text;
    }
    let mut bounded: String = text.chars().take(CAUSE_LIMIT).collect();
    bounded.push('\u{2026}');
    bounded
}

/// Limits the total number of HTTP attempts shared by nested retry layers.
///
/// A model request must not multiply attempts when the send layer and the
/// pre-content stream layer both retry. Every HTTP request takes one unit;
/// `attempts` is the number taken, `retries` is that minus one.
#[derive(Debug)]
pub struct AttemptBudget {
    pub(crate) id: String,
    pub(super) events: Option<tokio::sync::mpsc::Sender<crate::native_engine::tool_loop::EngineEvent>>,
    max: u32,
    used: AtomicU32,
    /// This budget authorizes a replacement POST: the transport must not add a
    /// hidden request through redirects or reqwest's internal retries.
    single_post: bool,
}

impl AttemptBudget {
    pub fn configured() -> Self {
        Self::new(crate::config::OrchestrationConfig::max_retries().saturating_add(1))
    }

    pub fn new(max: u32) -> Self {
        Self {
            max: max.max(1),
            id: uuid::Uuid::new_v4().to_string(),
            events: super::retry_events::sender(),
            used: AtomicU32::new(0),
            single_post: false,
        }
    }

    /// One replacement POST, and no physical request the budget did not
    /// authorize. The transport uses a client without redirects or internal
    /// retries for this budget.
    pub fn single_attempt() -> Self {
        Self {
            single_post: true,
            ..Self::new(1)
        }
    }

    pub fn is_single_post(&self) -> bool {
        self.single_post
    }

    /// Take the next 0-based attempt index, or `None` when the budget is spent.
    pub fn take(&self) -> Option<u32> {
        let mut current = self.used.load(Ordering::Relaxed);
        loop {
            if current >= self.max {
                return None;
            }
            match self.used.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(current),
                Err(actual) => current = actual,
            }
        }
    }

    pub fn used(&self) -> u32 {
        self.used.load(Ordering::Acquire)
    }

    pub fn max(&self) -> u32 {
        self.max
    }

    pub fn remaining(&self) -> u32 {
        self.max.saturating_sub(self.used())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_causes_are_sanitized_and_url_queries_are_dropped() {
        let error = anyhow::anyhow!(
            "error sending request for url (https://user:secret@api.example.com:8443/v1/messages?api_key=query-secret&x=1)"
        )
        .context("Authorization: Bearer sk-ant-abcdefghijklmnop")
        .context("Cookie: session=cookie-secret");
        let cause = sanitized_chain(&error);
        for secret in [
            "secret",
            "query-secret",
            "sk-ant-abcdefghijklmnop",
            "cookie-secret",
        ] {
            assert!(!cause.contains(secret), "{secret}: {cause}");
        }
        // Scheme, host and a non-default port are kept; default ports are omitted.
        assert!(cause.contains("https://api.example.com:8443"), "{cause}");
        assert!(!cause.contains("/v1/messages"), "{cause}");
    }

    #[test]
    fn diagnostic_metadata_round_trips_and_cannot_be_faked_inside_a_body() {
        let failure = RequestFailure {
            stage: RequestStage::Stream,
            class: ErrorClass::Transient,
            status: None,
            attempts: Some(3),
            content_started: Some(true),
            stream_body_timeout: false,
            stream_body_disconnect: false,
            terminal_marker: None,
            cause: "body [stage=send; class=permanent] trailing".into(),
            server_request_id: None,
            target_url: None,
            proxy_url: None,
        };
        let summary = parse_failure_summary(&failure.diagnostic()).unwrap();
        assert_eq!(summary.stage, "stream");
        assert_eq!(summary.class, "transient");
        assert_eq!(summary.attempts, Some(3));
        assert_eq!(summary.retries, Some(2));
        assert_eq!(summary.content_started, Some(true));

        let provider_text = "Model request failed: body [stage=send; class=transient] trailing";
        assert_eq!(parse_failure_summary(provider_text), None);
        assert_eq!(parse_failure_summary("error sending request"), None);
    }

    #[test]
    fn budget_bounds_nested_layers() {
        let budget = AttemptBudget::new(3);
        assert_eq!(budget.take(), Some(0));
        assert_eq!(budget.take(), Some(1));
        assert_eq!(budget.take(), Some(2));
        assert_eq!(budget.take(), None);
        assert_eq!(budget.used(), 3);
        assert_eq!(budget.remaining(), 0);
        assert_eq!(AttemptBudget::new(0).max(), 1);
    }

    #[test]
    fn endpoint_extraction_sanitizes_target_and_proxy_urls() {
        let error = anyhow::anyhow!(
            "error sending request for url (https://user:secret@api.example.com:8443/v1/chat?key=123): proxy connect error via http://proxyuser:proxypass@127.0.0.1:7890/path"
        );
        let failure = RequestFailure::from_error(&error, 1);
        assert_eq!(failure.target_url(), Some("https://api.example.com:8443"));
        assert_eq!(failure.proxy_url(), Some("http://127.0.0.1:7890"));
        let json = failure.as_json();
        assert_eq!(json["targetUrl"], "https://api.example.com:8443");
        assert_eq!(json["proxyUrl"], "http://127.0.0.1:7890");
        assert!(!json.to_string().contains("secret"));
        assert!(!json.to_string().contains("proxypass"));
    }

    #[test]
    fn no_proxy_matching_respects_wildcards_and_suffixes() {
        let target = reqwest::Url::parse("https://api.internal.example.com:8443/v1").unwrap();
        assert!(host_matches_no_proxy(&target, "localhost, .example.com"));
        assert!(host_matches_no_proxy(&target, "*"));
        assert!(host_matches_no_proxy(&target, "api.internal.example.com:8443"));
        assert!(!host_matches_no_proxy(&target, "api.internal.example.com:9000"));
        assert!(!host_matches_no_proxy(&target, "other.com"));
    }
}
