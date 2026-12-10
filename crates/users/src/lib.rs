//! User accounts for a multi-user DeepSeek Code server.
//!
//! A [`UserStore`] keeps accounts, login sessions and server-wide account
//! settings in one SQLite file. Passwords are stored as Argon2id hashes and
//! session tokens only as their SHA-256, so a copy of the database grants no
//! access. The first account to register becomes an administrator; after that
//! registration stays open until an administrator closes it.
//!
//! Each account owns a data directory ([`UserStore::user_dir`]) that holds its
//! sessions, model configuration, memory and other state, exactly as a
//! single-user data directory does.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// How long a login stays valid without being used.
pub const SESSION_TTL_DAYS: i64 = 30;
pub const MIN_PASSWORD_LEN: usize = 8;
pub const MAX_PASSWORD_LEN: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    Member,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Member => "member",
        }
    }

    fn parse(value: &str) -> Role {
        if value == "admin" {
            Role::Admin
        } else {
            Role::Member
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct User {
    pub id: String,
    pub username: String,
    pub role: Role,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
}

impl User {
    pub fn is_admin(&self) -> bool {
        self.role == Role::Admin
    }
}

/// A successful login: the account and the bearer token for later requests.
#[derive(Debug)]
pub struct Login {
    pub user: User,
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

/// Failures a client can act on. [`UserError::code`] is stable for clients
/// that show their own localized message.
#[derive(Debug, thiserror::Error)]
pub enum UserError {
    #[error("Username must be 3 to 32 letters, digits, dots, dashes or underscores")]
    InvalidUsername,
    #[error("Password must be {MIN_PASSWORD_LEN} to {MAX_PASSWORD_LEN} characters")]
    WeakPassword,
    #[error("That username is taken")]
    UsernameTaken,
    #[error("Registration is closed on this server; ask an administrator for an account")]
    RegistrationClosed,
    #[error("Wrong username or password")]
    InvalidCredentials,
    #[error("This account is disabled; ask an administrator to enable it")]
    Disabled,
    #[error("No such user")]
    NotFound,
    #[error("The server needs at least one active administrator")]
    LastAdmin,
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

impl UserError {
    pub fn code(&self) -> &'static str {
        match self {
            UserError::InvalidUsername => "invalid_username",
            UserError::WeakPassword => "weak_password",
            UserError::UsernameTaken => "username_taken",
            UserError::RegistrationClosed => "registration_closed",
            UserError::InvalidCredentials => "invalid_credentials",
            UserError::Disabled => "disabled",
            UserError::NotFound => "not_found",
            UserError::LastAdmin => "last_admin",
            UserError::Storage(_) => "storage",
        }
    }
}

impl From<rusqlite::Error> for UserError {
    fn from(error: rusqlite::Error) -> Self {
        UserError::Storage(error.into())
    }
}

pub type Result<T> = std::result::Result<T, UserError>;

pub struct UserStore {
    conn: Mutex<Connection>,
    root: PathBuf,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    username TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL,
    disabled INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS sessions_user ON sessions(user_id);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

impl UserStore {
    /// Opens (or creates) `<root>/users.db`. Each account's data directory is
    /// `<root>/<id>`; ids are hexadecimal, so they never meet the database files.
    pub fn open(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root).map_err(anyhow::Error::from)?;
        let conn = Connection::open(root.join("users.db"))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Mutex::new(conn),
            root: root.to_path_buf(),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The data directory owned by one account.
    pub fn user_dir(&self, user_id: &str) -> PathBuf {
        self.root.join(user_id)
    }

    pub fn has_users(&self) -> Result<bool> {
        Ok(self
            .conn()
            .query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |row| row.get(0))?)
    }

    /// Open by default; an administrator may close it. Always open while the
    /// server has no account, so the first administrator can register.
    pub fn registration_open(&self) -> Result<bool> {
        if !self.has_users()? {
            return Ok(true);
        }
        Ok(self.setting("registration_open")?.as_deref() != Some("false"))
    }

    pub fn set_registration_open(&self, open: bool) -> Result<()> {
        self.conn().execute(
            "INSERT INTO settings(key, value) VALUES('registration_open', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![if open { "true" } else { "false" }],
        )?;
        Ok(())
    }

    fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Creates an account. The first account is an administrator.
    pub fn register(&self, username: &str, password: &str) -> Result<User> {
        let username = validate_username(username)?;
        validate_password(password)?;
        let hash = hash_password(password)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let first: bool = tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM users)", [], |row| {
            row.get(0)
        })?;
        if !first {
            let closed: Option<String> = tx
                .query_row(
                    "SELECT value FROM settings WHERE key = 'registration_open'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            if closed.as_deref() == Some("false") {
                return Err(UserError::RegistrationClosed);
            }
        }
        let user = User {
            id: uuid::Uuid::new_v4().simple().to_string(),
            username: username.to_owned(),
            role: if first { Role::Admin } else { Role::Member },
            disabled: false,
            created_at: Utc::now(),
        };
        insert_user(&tx, &user, &hash)?;
        tx.commit()?;
        Ok(user)
    }

    /// An administrator adds an account; works while registration is closed.
    pub fn create_user(&self, username: &str, password: &str, role: Role) -> Result<User> {
        let username = validate_username(username)?;
        validate_password(password)?;
        let hash = hash_password(password)?;
        let user = User {
            id: uuid::Uuid::new_v4().simple().to_string(),
            username: username.to_owned(),
            role,
            disabled: false,
            created_at: Utc::now(),
        };
        insert_user(&self.conn(), &user, &hash)?;
        Ok(user)
    }

    pub fn login(&self, username: &str, password: &str) -> Result<Login> {
        let row = self
            .conn()
            .query_row(
                &format!("SELECT {USER_COLUMNS}, password_hash FROM users WHERE username = ?1"),
                params![username.trim()],
                |row| Ok((user_from_row(row)?, row.get::<_, String>(5)?)),
            )
            .optional()?;
        let Some((user, hash)) = row else {
            // Spend the same time as a real check so response timing does not
            // reveal which usernames exist.
            let _ = verify_password(password, DUMMY_HASH);
            return Err(UserError::InvalidCredentials);
        };
        if !verify_password(password, &hash) {
            return Err(UserError::InvalidCredentials);
        }
        if user.disabled {
            return Err(UserError::Disabled);
        }
        let token = new_token();
        let expires_at = Utc::now() + Duration::days(SESSION_TTL_DAYS);
        let conn = self.conn();
        conn.execute(
            "DELETE FROM sessions WHERE expires_at < ?1",
            params![Utc::now().to_rfc3339()],
        )?;
        conn.execute(
            "INSERT INTO sessions(token_hash, user_id, expires_at, created_at) VALUES(?1, ?2, ?3, ?4)",
            params![token_hash(&token), user.id, expires_at.to_rfc3339(), Utc::now().to_rfc3339()],
        )?;
        Ok(Login {
            user,
            token,
            expires_at,
        })
    }

    /// The active account behind a session token, sliding its expiry forward.
    pub fn authenticate(&self, token: &str) -> Result<Option<User>> {
        let hash = token_hash(token.trim());
        let conn = self.conn();
        let found = conn
            .query_row(
                &format!(
                    "SELECT {}, s.expires_at FROM sessions s JOIN users u ON u.id = s.user_id
                     WHERE s.token_hash = ?1",
                    USER_COLUMNS
                        .split(", ")
                        .map(|column| format!("u.{column}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                params![hash],
                |row| Ok((user_from_row(row)?, row.get::<_, String>(5)?)),
            )
            .optional()?;
        let Some((user, expires_at)) = found else {
            return Ok(None);
        };
        let now = Utc::now();
        let expires_at = DateTime::parse_from_rfc3339(&expires_at)
            .map(|at| at.with_timezone(&Utc))
            .unwrap_or(now);
        if expires_at <= now || user.disabled {
            conn.execute("DELETE FROM sessions WHERE token_hash = ?1", params![hash])?;
            return Ok(None);
        }
        // Slide the expiry at most once a day rather than write on every request.
        if expires_at - now > Duration::days(SESSION_TTL_DAYS - 1) {
            return Ok(Some(user));
        }
        conn.execute(
            "UPDATE sessions SET expires_at = ?2 WHERE token_hash = ?1",
            params![hash, (now + Duration::days(SESSION_TTL_DAYS)).to_rfc3339()],
        )?;
        Ok(Some(user))
    }

    pub fn logout(&self, token: &str) -> Result<()> {
        self.conn().execute(
            "DELETE FROM sessions WHERE token_hash = ?1",
            params![token_hash(token.trim())],
        )?;
        Ok(())
    }

    pub fn get(&self, user_id: &str) -> Result<User> {
        self.conn()
            .query_row(
                &format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"),
                params![user_id],
                user_from_row,
            )
            .optional()?
            .ok_or(UserError::NotFound)
    }

    pub fn list(&self) -> Result<Vec<User>> {
        let conn = self.conn();
        let mut statement = conn.prepare(&format!(
            "SELECT {USER_COLUMNS} FROM users ORDER BY created_at"
        ))?;
        let users = statement
            .query_map([], user_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(users)
    }

    /// The account holder changes their own password; other logins end.
    pub fn change_password(&self, user_id: &str, current: &str, new: &str) -> Result<()> {
        let hash: String = self
            .conn()
            .query_row(
                "SELECT password_hash FROM users WHERE id = ?1",
                params![user_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(UserError::NotFound)?;
        if !verify_password(current, &hash) {
            return Err(UserError::InvalidCredentials);
        }
        self.set_password(user_id, new)
    }

    /// Sets a password and ends every login of that account.
    pub fn set_password(&self, user_id: &str, password: &str) -> Result<()> {
        validate_password(password)?;
        let hash = hash_password(password)?;
        let conn = self.conn();
        if conn.execute(
            "UPDATE users SET password_hash = ?2 WHERE id = ?1",
            params![user_id, hash],
        )? == 0
        {
            return Err(UserError::NotFound);
        }
        conn.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?;
        Ok(())
    }

    /// Disabling ends every login of that account.
    pub fn set_disabled(&self, user_id: &str, disabled: bool) -> Result<User> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let user = get_user(&tx, user_id)?;
        if disabled && user.is_admin() && !user.disabled && active_admins(&tx)? <= 1 {
            return Err(UserError::LastAdmin);
        }
        tx.execute(
            "UPDATE users SET disabled = ?2 WHERE id = ?1",
            params![user_id, disabled],
        )?;
        if disabled {
            tx.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?;
        }
        let user = get_user(&tx, user_id)?;
        tx.commit()?;
        Ok(user)
    }

    pub fn set_role(&self, user_id: &str, role: Role) -> Result<User> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let user = get_user(&tx, user_id)?;
        if role == Role::Member && user.is_admin() && !user.disabled && active_admins(&tx)? <= 1 {
            return Err(UserError::LastAdmin);
        }
        tx.execute(
            "UPDATE users SET role = ?2 WHERE id = ?1",
            params![user_id, role.as_str()],
        )?;
        let user = get_user(&tx, user_id)?;
        tx.commit()?;
        Ok(user)
    }
}

const USER_COLUMNS: &str = "id, username, role, disabled, created_at";

/// A valid Argon2id hash of a random password, verified when the username is
/// unknown so that both paths cost the same.
const DUMMY_HASH: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$Yb3FqZ3ZcwbFJqGRmjlV1mHzhCOtRTDDj0CZjdNjvJs";

fn user_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    let created_at: String = row.get(4)?;
    Ok(User {
        id: row.get(0)?,
        username: row.get(1)?,
        role: Role::parse(&row.get::<_, String>(2)?),
        disabled: row.get(3)?,
        created_at: DateTime::parse_from_rfc3339(&created_at)
            .map(|at| at.with_timezone(&Utc))
            .unwrap_or_default(),
    })
}

fn get_user(conn: &Connection, user_id: &str) -> Result<User> {
    conn.query_row(
        &format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"),
        params![user_id],
        user_from_row,
    )
    .optional()?
    .ok_or(UserError::NotFound)
}

fn active_admins(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM users WHERE role = 'admin' AND disabled = 0",
        [],
        |row| row.get(0),
    )?)
}

fn insert_user(conn: &Connection, user: &User, hash: &str) -> Result<()> {
    let inserted = conn.execute(
        "INSERT INTO users(id, username, password_hash, role, disabled, created_at)
         VALUES(?1, ?2, ?3, ?4, 0, ?5)",
        params![
            user.id,
            user.username,
            hash,
            user.role.as_str(),
            user.created_at.to_rfc3339()
        ],
    );
    match inserted {
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            Err(UserError::UsernameTaken)
        }
        other => other.map(|_| ()).map_err(Into::into),
    }
}

fn validate_username(username: &str) -> Result<&str> {
    let username = username.trim();
    let valid = (3..=32).contains(&username.chars().count())
        && username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if valid {
        Ok(username)
    } else {
        Err(UserError::InvalidUsername)
    }
}

fn validate_password(password: &str) -> Result<()> {
    let length = password.chars().count();
    if (MIN_PASSWORD_LEN..=MAX_PASSWORD_LEN).contains(&length) && !password.trim().is_empty() {
        Ok(())
    } else {
        Err(UserError::WeakPassword)
    }
}

fn hash_password(password: &str) -> Result<String> {
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let salt = SaltString::encode_b64(&salt).map_err(|error| anyhow::anyhow!("salt: {error}"))?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|error| anyhow::anyhow!("hash password: {error}"))?
        .to_string())
}

fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
        .unwrap_or(false)
}

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("dcu_{}", hex(&bytes))
}

fn token_hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether a bearer value is a user session token rather than an access key.
pub fn is_session_token(value: &str) -> bool {
    value.trim().starts_with("dcu_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, UserStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = UserStore::open(dir.path()).unwrap();
        (dir, store)
    }

    #[test]
    fn first_user_is_admin_and_later_users_are_members() {
        let (_dir, store) = store();
        assert!(store.registration_open().unwrap());
        let first = store.register("alice", "correct horse").unwrap();
        let second = store.register("bob", "battery staple").unwrap();
        assert_eq!(first.role, Role::Admin);
        assert_eq!(second.role, Role::Member);
        assert_ne!(store.user_dir(&first.id), store.user_dir(&second.id));
    }

    #[test]
    fn usernames_are_unique_ignoring_case_and_validated() {
        let (_dir, store) = store();
        store.register("alice", "correct horse").unwrap();
        assert!(matches!(
            store.register("ALICE", "correct horse"),
            Err(UserError::UsernameTaken)
        ));
        assert!(matches!(
            store.register("al", "correct horse"),
            Err(UserError::InvalidUsername)
        ));
        assert!(matches!(
            store.register("a l i c e", "correct horse"),
            Err(UserError::InvalidUsername)
        ));
        assert!(matches!(
            store.register("carol", "short"),
            Err(UserError::WeakPassword)
        ));
        assert!(matches!(
            store.register("carol", "        "),
            Err(UserError::WeakPassword)
        ));
    }

    #[test]
    fn login_issues_a_token_that_authenticates_until_logout() {
        let (_dir, store) = store();
        let alice = store.register("alice", "correct horse").unwrap();
        assert!(matches!(
            store.login("alice", "wrong horse"),
            Err(UserError::InvalidCredentials)
        ));
        assert!(matches!(
            store.login("nobody", "correct horse"),
            Err(UserError::InvalidCredentials)
        ));
        let login = store.login("Alice", "correct horse").unwrap();
        assert!(is_session_token(&login.token));
        assert_eq!(
            store.authenticate(&login.token).unwrap().unwrap().id,
            alice.id
        );
        store.logout(&login.token).unwrap();
        assert!(store.authenticate(&login.token).unwrap().is_none());
        assert!(store.authenticate("dcu_forged").unwrap().is_none());
    }

    #[test]
    fn the_database_never_holds_passwords_or_tokens() {
        let (dir, store) = store();
        store.register("alice", "correct horse").unwrap();
        let login = store.login("alice", "correct horse").unwrap();
        drop(store);
        let conn = Connection::open(dir.path().join("users.db")).unwrap();
        let dump: String = conn
            .query_row(
                "SELECT group_concat(password_hash) || (SELECT group_concat(token_hash) FROM sessions) FROM users",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!dump.contains("correct horse"));
        assert!(!dump.contains(&login.token));
    }

    #[test]
    fn closed_registration_blocks_sign_up_but_not_admin_creation() {
        let (_dir, store) = store();
        store.register("alice", "correct horse").unwrap();
        store.set_registration_open(false).unwrap();
        assert!(!store.registration_open().unwrap());
        assert!(matches!(
            store.register("bob", "battery staple"),
            Err(UserError::RegistrationClosed)
        ));
        let bob = store
            .create_user("bob", "battery staple", Role::Member)
            .unwrap();
        assert!(store.login("bob", "battery staple").is_ok());
        assert_eq!(store.list().unwrap().len(), 2);
        assert_eq!(store.get(&bob.id).unwrap().username, "bob");
    }

    #[test]
    fn disabling_or_resetting_a_password_ends_existing_logins() {
        let (_dir, store) = store();
        store.register("alice", "correct horse").unwrap();
        let bob = store.register("bob", "battery staple").unwrap();
        let login = store.login("bob", "battery staple").unwrap();
        store.set_disabled(&bob.id, true).unwrap();
        assert!(store.authenticate(&login.token).unwrap().is_none());
        assert!(matches!(
            store.login("bob", "battery staple"),
            Err(UserError::Disabled)
        ));
        store.set_disabled(&bob.id, false).unwrap();
        let login = store.login("bob", "battery staple").unwrap();
        store.set_password(&bob.id, "new password!").unwrap();
        assert!(store.authenticate(&login.token).unwrap().is_none());
        assert!(matches!(
            store.change_password(&bob.id, "battery staple", "another one"),
            Err(UserError::InvalidCredentials)
        ));
        store
            .change_password(&bob.id, "new password!", "another one")
            .unwrap();
        assert!(store.login("bob", "another one").is_ok());
    }

    #[test]
    fn the_last_active_admin_cannot_be_disabled_or_demoted() {
        let (_dir, store) = store();
        let alice = store.register("alice", "correct horse").unwrap();
        let bob = store.register("bob", "battery staple").unwrap();
        assert!(matches!(
            store.set_disabled(&alice.id, true),
            Err(UserError::LastAdmin)
        ));
        assert!(matches!(
            store.set_role(&alice.id, Role::Member),
            Err(UserError::LastAdmin)
        ));
        store.set_role(&bob.id, Role::Admin).unwrap();
        store.set_role(&alice.id, Role::Member).unwrap();
        assert!(!store.get(&alice.id).unwrap().is_admin());
    }

    #[test]
    fn the_dummy_hash_is_a_valid_argon2_hash() {
        assert!(PasswordHash::new(DUMMY_HASH).is_ok());
    }
}
