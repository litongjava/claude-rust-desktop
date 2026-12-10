//! OAuth 2.1 storage shared by the dc-server MCP endpoint.
//!
//! The HTTP layer owns routing and responses; this module only issues
//! authorization codes and tokens, validates PKCE, and keeps token hashes on
//! disk. Authorization codes live in memory, while grants survive restarts in
//! `<data_dir>/mcp/server/grants.json`.

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const AUTHORIZATION_CODE_TTL_SECONDS: i64 = 10 * 60;
const ACCESS_TOKEN_TTL_SECONDS: i64 = 60 * 60;
const REFRESH_TOKEN_TTL_SECONDS: i64 = 30 * 24 * 60 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientCredentials {
    pub client_id: String,
    pub client_secret: String,
}

/// `<data_dir>/mcp/server/client.json`. Creates the file (mode 0600 on unix) with a new
/// pair on first call; later calls return the same pair.
pub fn load_or_create_client(data_dir: &Path) -> Result<ClientCredentials> {
    let path = client_path(data_dir);
    if let Some(credentials) = read_client(&path)? {
        return Ok(credentials);
    }

    let dir = server_dir(data_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("Creating {}", dir.display()))?;

    let credentials = ClientCredentials {
        client_id: new_secret(),
        client_secret: new_secret(),
    };
    let bytes = serde_json::to_vec_pretty(&credentials)?;
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(&path) {
        Ok(_) => {
            restrict(&path)?;
            Ok(credentials)
        }
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            read_client(&path)?.ok_or_else(|| anyhow!("client.json disappeared after creation"))
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, Clone)]
pub struct AuthorizationRequest {
    pub client_id: String,
    pub redirect_uri: String,
    /// PKCE, base64url without padding.
    pub code_challenge: String,
    /// Must be "S256".
    pub code_challenge_method: String,
    /// dcl mode id the grant is bound to.
    pub mode: String,
    /// Initial workspace path chosen on the consent page.
    pub workspace: Option<String>,
    /// The account that approved the grant on a multi-user server; `None` is
    /// the server owner.
    pub account: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Grant {
    /// Stable across refreshes: keys the state a client keeps between sessions.
    pub id: String,
    pub mode: String,
    pub workspace: Option<String>,
    pub client_id: String,
    pub account: Option<String>,
}

#[derive(Debug)]
pub struct OAuthStore {
    data_dir: PathBuf,
    codes: Mutex<HashMap<String, PendingCode>>,
    grants: Mutex<()>,
}

#[derive(Debug)]
struct PendingCode {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    mode: String,
    workspace: Option<String>,
    account: Option<String>,
    expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredGrant {
    #[serde(default)]
    id: String,
    mode: String,
    workspace: Option<String>,
    client_id: String,
    access_hash: String,
    access_expires_at: i64,
    refresh_hash: String,
    refresh_expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
}

impl OAuthStore {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            codes: Mutex::new(HashMap::new()),
            grants: Mutex::new(()),
        }
    }

    /// Validates client_id against client.json and method == "S256", then returns a
    /// single-use authorization code valid for 10 minutes (kept in memory only).
    pub fn issue_code(&self, request: AuthorizationRequest) -> Result<String> {
        let credentials = load_or_create_client(&self.data_dir)?;
        if !constant_time_eq(
            request.client_id.as_bytes(),
            credentials.client_id.as_bytes(),
        ) {
            bail!("invalid_client");
        }
        if request.code_challenge_method != "S256" || request.code_challenge.is_empty() {
            bail!("invalid_request");
        }

        let current = now();
        let code = new_secret();
        let pending = PendingCode {
            client_id: request.client_id,
            redirect_uri: request.redirect_uri,
            code_challenge: request.code_challenge,
            mode: request.mode,
            workspace: request.workspace,
            account: request.account,
            expires_at: current + AUTHORIZATION_CODE_TTL_SECONDS,
        };
        let mut codes = self.codes.lock().unwrap_or_else(|error| error.into_inner());
        codes.retain(|_, pending| pending.expires_at > current);
        codes.insert(code.clone(), pending);
        Ok(code)
    }

    /// grant_type=authorization_code. Checks client_id+client_secret (constant-time),
    /// that the code exists, is unexpired, was issued to this client and redirect_uri,
    /// and that BASE64URL_NOPAD(SHA256(code_verifier)) == code_challenge. The code is
    /// removed on every attempt (success or failure). Issues tokens.
    pub fn exchange_code(
        &self,
        client_id: &str,
        client_secret: &str,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
    ) -> Result<TokenResponse> {
        // A code is single-use even when the attempt fails.
        let pending = self
            .codes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(code);

        let credentials = load_or_create_client(&self.data_dir)?;
        if !constant_time_eq(client_id.as_bytes(), credentials.client_id.as_bytes())
            || !constant_time_eq(
                client_secret.as_bytes(),
                credentials.client_secret.as_bytes(),
            )
        {
            bail!("invalid_client");
        }

        let pending = pending.ok_or_else(|| anyhow!("invalid_grant"))?;
        let current = now();
        if pending.expires_at <= current {
            bail!("invalid_grant");
        }
        if !constant_time_eq(pending.client_id.as_bytes(), client_id.as_bytes()) {
            bail!("invalid_grant");
        }
        if pending.redirect_uri != redirect_uri {
            bail!("invalid_grant");
        }
        let challenge = pkce_challenge(code_verifier);
        if !constant_time_eq(challenge.as_bytes(), pending.code_challenge.as_bytes()) {
            bail!("invalid_grant");
        }

        let access_token = new_access_token();
        let refresh_token = new_refresh_token();
        self.store_grant(StoredGrant {
            id: uuid::Uuid::new_v4().simple().to_string(),
            mode: pending.mode,
            workspace: pending.workspace,
            client_id: pending.client_id,
            access_hash: hash_token(&access_token),
            access_expires_at: current + ACCESS_TOKEN_TTL_SECONDS,
            refresh_hash: hash_token(&refresh_token),
            refresh_expires_at: current + REFRESH_TOKEN_TTL_SECONDS,
            account: pending.account,
        })?;
        Ok(TokenResponse {
            access_token,
            refresh_token,
            expires_in: ACCESS_TOKEN_TTL_SECONDS as u64,
        })
    }

    /// grant_type=refresh_token. Checks client credentials; rotates: the old refresh
    /// token stops working, a new access+refresh pair is returned for the same grant.
    pub fn refresh(
        &self,
        client_id: &str,
        client_secret: &str,
        refresh_token: &str,
    ) -> Result<TokenResponse> {
        let credentials = load_or_create_client(&self.data_dir)?;
        if !constant_time_eq(client_id.as_bytes(), credentials.client_id.as_bytes())
            || !constant_time_eq(
                client_secret.as_bytes(),
                credentials.client_secret.as_bytes(),
            )
        {
            bail!("invalid_client");
        }

        let _guard = self
            .grants
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let current = now();
        let mut grants = read_grants(&self.data_dir)?;
        let old_refresh_hash = hash_token(refresh_token);
        let index = grants
            .iter()
            .position(|grant| {
                constant_time_eq(grant.refresh_hash.as_bytes(), old_refresh_hash.as_bytes())
            })
            .ok_or_else(|| anyhow!("invalid_grant"))?;
        if grants[index].refresh_expires_at <= current {
            bail!("invalid_grant");
        }
        if !constant_time_eq(grants[index].client_id.as_bytes(), client_id.as_bytes()) {
            bail!("invalid_grant");
        }

        let access_token = new_access_token();
        let refresh_token = new_refresh_token();
        let grant = &mut grants[index];
        grant.access_hash = hash_token(&access_token);
        grant.access_expires_at = current + ACCESS_TOKEN_TTL_SECONDS;
        grant.refresh_hash = hash_token(&refresh_token);
        grant.refresh_expires_at = current + REFRESH_TOKEN_TTL_SECONDS;
        grants.retain(|stored| stored.refresh_expires_at > current);
        write_grants(&self.data_dir, &grants)?;

        Ok(TokenResponse {
            access_token,
            refresh_token,
            expires_in: ACCESS_TOKEN_TTL_SECONDS as u64,
        })
    }

    /// Returns the grant for a valid, unexpired access token, else None.
    pub fn validate_access(&self, access_token: &str) -> Option<Grant> {
        let current = now();
        let access_hash = hash_token(access_token);
        read_grants(&self.data_dir)
            .ok()?
            .into_iter()
            .find(|grant| {
                grant.access_expires_at > current
                    && constant_time_eq(grant.access_hash.as_bytes(), access_hash.as_bytes())
            })
            .map(|grant| Grant {
                id: grant.id,
                mode: grant.mode,
                workspace: grant.workspace,
                client_id: grant.client_id,
                account: grant.account,
            })
    }

    /// Removes every stored grant.
    pub fn revoke_all(&self) -> Result<()> {
        self.codes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
        let _guard = self
            .grants
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        write_grants(&self.data_dir, &[])
    }

    /// Removes every grant an account approved, and its pending codes, so a
    /// disabled account or one whose password changed loses MCP access.
    pub fn revoke_account(&self, account: &str) -> Result<()> {
        self.codes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|_, pending| pending.account.as_deref() != Some(account));
        let _guard = self
            .grants
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut grants = read_grants(&self.data_dir)?;
        grants.retain(|grant| grant.account.as_deref() != Some(account));
        write_grants(&self.data_dir, &grants)
    }

    fn store_grant(&self, grant: StoredGrant) -> Result<()> {
        let _guard = self
            .grants
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let current = now();
        let mut grants = read_grants(&self.data_dir)?;
        grants.retain(|stored| stored.refresh_expires_at > current);
        grants.push(grant);
        write_grants(&self.data_dir, &grants)
    }
}

fn server_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("mcp").join("server")
}

fn client_path(data_dir: &Path) -> PathBuf {
    server_dir(data_dir).join("client.json")
}

fn grants_path(data_dir: &Path) -> PathBuf {
    server_dir(data_dir).join("grants.json")
}

fn read_client(path: &Path) -> Result<Option<ClientCredentials>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("Parsing {}", path.display()))
            .map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

fn read_grants(data_dir: &Path) -> Result<Vec<StoredGrant>> {
    let path = grants_path(data_dir);
    match std::fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("Parsing {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

fn write_grants(data_dir: &Path, grants: &[StoredGrant]) -> Result<()> {
    let dir = server_dir(data_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("Creating {}", dir.display()))?;
    let path = grants_path(data_dir);
    let bytes = serde_json::to_vec_pretty(grants)?;
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(&path)?;
    restrict(&path)
}

#[cfg(unix)]
fn restrict(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("Restricting {}", path.display()))
}

#[cfg(not(unix))]
fn restrict(_path: &Path) -> Result<()> {
    Ok(())
}

fn new_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn new_access_token() -> String {
    format!("dcm_at_{}", new_secret())
}

fn new_refresh_token() -> String {
    format!("dcm_rt_{}", new_secret())
}

fn hash_token(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// BASE64URL_NOPAD(SHA-256(verifier)), the S256 PKCE challenge.
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

fn now() -> i64 {
    #[cfg(test)]
    {
        TEST_TIME_OFFSET.with(|offset| chrono::Utc::now().timestamp() + offset.get())
    }
    #[cfg(not(test))]
    {
        chrono::Utc::now().timestamp()
    }
}

#[cfg(test)]
thread_local! {
    static TEST_TIME_OFFSET: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
struct TimeOffsetGuard;

#[cfg(test)]
impl Drop for TimeOffsetGuard {
    fn drop(&mut self) {
        TEST_TIME_OFFSET.with(|offset| offset.set(0));
    }
}

#[cfg(test)]
fn advance_time(seconds: i64) -> TimeOffsetGuard {
    TEST_TIME_OFFSET.with(|offset| offset.set(offset.get() + seconds));
    TimeOffsetGuard
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const REDIRECT_URI: &str = "https://example.test/callback";
    const MODE: &str = "coding";
    const WORKSPACE: &str = "/tmp/project";

    fn setup() -> (tempfile::TempDir, OAuthStore, ClientCredentials) {
        let dir = tempfile::tempdir().unwrap();
        let credentials = load_or_create_client(dir.path()).unwrap();
        let store = OAuthStore::new(dir.path().to_path_buf());
        (dir, store, credentials)
    }

    fn authorization_request(
        credentials: &ClientCredentials,
        redirect_uri: &str,
    ) -> AuthorizationRequest {
        AuthorizationRequest {
            client_id: credentials.client_id.clone(),
            redirect_uri: redirect_uri.to_string(),
            code_challenge: pkce_challenge(VERIFIER),
            code_challenge_method: "S256".to_string(),
            mode: MODE.to_string(),
            workspace: Some(WORKSPACE.to_string()),
            account: None,
        }
    }

    fn issue(store: &OAuthStore, credentials: &ClientCredentials) -> String {
        store
            .issue_code(authorization_request(credentials, REDIRECT_URI))
            .unwrap()
    }

    fn exchange(
        store: &OAuthStore,
        credentials: &ClientCredentials,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
    ) -> Result<TokenResponse> {
        store.exchange_code(
            &credentials.client_id,
            &credentials.client_secret,
            code,
            redirect_uri,
            verifier,
        )
    }

    #[test]
    fn client_credentials_are_created_once_with_private_mode() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create_client(dir.path()).unwrap();
        let second = load_or_create_client(dir.path()).unwrap();

        assert_eq!(first.client_id, second.client_id);
        assert_eq!(first.client_secret, second.client_secret);
        assert_eq!(first.client_id.len(), 64);
        assert_eq!(first.client_secret.len(), 64);

        let path = dir.path().join("mcp/server/client.json");
        assert!(path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn authorization_code_flow_returns_bound_grant() {
        let (_dir, store, credentials) = setup();
        let code = issue(&store, &credentials);

        let tokens = exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap();

        assert_eq!(tokens.expires_in, 3600);
        assert!(tokens.access_token.starts_with("dcm_at_"));
        assert!(tokens.refresh_token.starts_with("dcm_rt_"));
        assert!(store
            .validate_access(&tokens.access_token)
            .is_some_and(|grant| grant.mode == MODE));

        let grant = store.validate_access(&tokens.access_token).unwrap();
        assert_eq!(grant.mode, MODE);
        assert_eq!(grant.workspace.as_deref(), Some(WORKSPACE));
        assert_eq!(grant.client_id, credentials.client_id);
    }

    #[test]
    fn wrong_verifier_fails_and_burns_the_code() {
        let (_dir, store, credentials) = setup();
        let code = issue(&store, &credentials);

        let error =
            exchange(&store, &credentials, &code, REDIRECT_URI, "wrong-verifier").unwrap_err();
        assert_eq!(error.to_string(), "invalid_grant");

        let error = exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap_err();
        assert_eq!(error.to_string(), "invalid_grant");
    }

    #[test]
    fn invalid_client_and_plain_challenge_method_are_rejected() {
        let (_dir, store, credentials) = setup();

        let mut plain = authorization_request(&credentials, REDIRECT_URI);
        plain.code_challenge_method = "plain".to_string();
        assert_eq!(
            store.issue_code(plain).unwrap_err().to_string(),
            "invalid_request"
        );

        let mut unknown_client = authorization_request(&credentials, REDIRECT_URI);
        unknown_client.client_id = "unknown-client".to_string();
        assert_eq!(
            store.issue_code(unknown_client).unwrap_err().to_string(),
            "invalid_client"
        );

        let code = issue(&store, &credentials);
        let error = store
            .exchange_code(
                &credentials.client_id,
                "wrong-secret",
                &code,
                REDIRECT_URI,
                VERIFIER,
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "invalid_client");
    }

    #[test]
    fn different_redirect_uri_is_rejected() {
        let (_dir, store, credentials) = setup();
        let code = issue(&store, &credentials);

        let error = exchange(
            &store,
            &credentials,
            &code,
            "https://other.test/callback",
            VERIFIER,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "invalid_grant");

        // The failed attempt consumed the code.
        let error = exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap_err();
        assert_eq!(error.to_string(), "invalid_grant");
    }

    #[test]
    fn expired_codes_and_access_tokens_are_rejected() {
        let (_dir, store, credentials) = setup();

        let code = issue(&store, &credentials);
        let _clock = advance_time(AUTHORIZATION_CODE_TTL_SECONDS + 60);
        let error = exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap_err();
        assert_eq!(error.to_string(), "invalid_grant");

        let code = issue(&store, &credentials);
        let tokens = exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap();
        assert!(store.validate_access(&tokens.access_token).is_some());

        let _expired = advance_time(ACCESS_TOKEN_TTL_SECONDS + 1);
        assert!(store.validate_access(&tokens.access_token).is_none());
    }

    #[test]
    fn refresh_rotates_tokens_and_invalidates_old_ones() {
        let (_dir, store, credentials) = setup();
        let code = issue(&store, &credentials);
        let first = exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap();

        let first_id = store.validate_access(&first.access_token).unwrap().id;
        assert_eq!(first_id.len(), 32);
        let second = store
            .refresh(
                &credentials.client_id,
                &credentials.client_secret,
                &first.refresh_token,
            )
            .unwrap();

        assert_ne!(first.access_token, second.access_token);
        assert_ne!(first.refresh_token, second.refresh_token);
        assert_eq!(second.expires_in, 3600);
        assert!(store.validate_access(&first.access_token).is_none());

        let grant = store.validate_access(&second.access_token).unwrap();
        assert_eq!(grant.id, first_id, "the grant keeps its id");
        assert_eq!(grant.mode, MODE);
        assert_eq!(grant.workspace.as_deref(), Some(WORKSPACE));

        let error = store
            .refresh(
                &credentials.client_id,
                &credentials.client_secret,
                &first.refresh_token,
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "invalid_grant");
    }

    #[test]
    fn grants_file_stores_only_hashes() {
        let (dir, store, credentials) = setup();
        let code = issue(&store, &credentials);
        let tokens = exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap();

        let path = dir.path().join("mcp/server/grants.json");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&tokens.access_token));
        assert!(!text.contains(&tokens.refresh_token));

        let grants: serde_json::Value = serde_json::from_str(&text).unwrap();
        let entry = &grants.as_array().unwrap()[0];
        assert_eq!(entry["mode"].as_str(), Some(MODE));
        assert_eq!(entry["workspace"].as_str(), Some(WORKSPACE));
        assert_eq!(entry["access_hash"].as_str().unwrap().len(), 64);
        assert_eq!(entry["refresh_hash"].as_str().unwrap().len(), 64);
    }

    #[test]
    fn grants_persist_across_store_instances() {
        let (dir, store, credentials) = setup();
        let code = issue(&store, &credentials);
        let tokens = exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap();
        drop(store);

        let reopened = OAuthStore::new(dir.path().to_path_buf());
        let grant = reopened.validate_access(&tokens.access_token).unwrap();
        assert_eq!(grant.mode, MODE);
        assert_eq!(grant.workspace.as_deref(), Some(WORKSPACE));
        assert_eq!(grant.client_id, credentials.client_id);
    }

    #[test]
    fn revoke_all_invalidates_every_token() {
        let (dir, store, credentials) = setup();
        let code = issue(&store, &credentials);
        let tokens = exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap();
        assert!(store.validate_access(&tokens.access_token).is_some());

        store.revoke_all().unwrap();

        assert!(store.validate_access(&tokens.access_token).is_none());
        let error = store
            .refresh(
                &credentials.client_id,
                &credentials.client_secret,
                &tokens.refresh_token,
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "invalid_grant");
        let text = std::fs::read_to_string(dir.path().join("mcp/server/grants.json")).unwrap();
        assert_eq!(text.trim(), "[]");
    }

    #[test]
    fn grants_remember_their_account_and_revoke_per_account() {
        let (_dir, store, credentials) = setup();
        let approve = |account: Option<&str>| {
            let mut request = authorization_request(&credentials, REDIRECT_URI);
            request.account = account.map(str::to_owned);
            let code = store.issue_code(request).unwrap();
            exchange(&store, &credentials, &code, REDIRECT_URI, VERIFIER).unwrap()
        };
        let alice = approve(Some("alice-id"));
        let bob = approve(Some("bob-id"));
        let owner = approve(None);
        let account = |tokens: &TokenResponse| {
            store
                .validate_access(&tokens.access_token)
                .map(|g| g.account)
        };
        assert_eq!(account(&alice), Some(Some("alice-id".into())));
        assert_eq!(account(&owner), Some(None));

        // A pending code of the revoked account is gone too.
        let mut request = authorization_request(&credentials, REDIRECT_URI);
        request.account = Some("alice-id".into());
        let pending = store.issue_code(request).unwrap();
        store.revoke_account("alice-id").unwrap();

        assert_eq!(account(&alice), None);
        assert!(store
            .refresh(
                &credentials.client_id,
                &credentials.client_secret,
                &alice.refresh_token
            )
            .is_err());
        assert!(exchange(&store, &credentials, &pending, REDIRECT_URI, VERIFIER).is_err());
        assert_eq!(account(&bob), Some(Some("bob-id".into())));
        assert_eq!(account(&owner), Some(None));
    }

    #[test]
    fn pkce_rfc7636_vector() {
        assert_eq!(
            pkce_challenge(VERIFIER),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
