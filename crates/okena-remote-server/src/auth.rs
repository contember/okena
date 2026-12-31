use base64::Engine as _;
use fs2::FileExt;
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

type HmacSha256 = Hmac<Sha256>;

/// Token time-to-live in seconds (14 days).
pub const TOKEN_TTL_SECS: u64 = 14 * 24 * 3600;

/// Most tokens kept, in memory and in the file.
const MAX_TOKENS: usize = 64;

/// Newest local desktop tokens that are not evicted ahead of paired devices: a
/// running desktop uses one of them.
const DESKTOP_TOKENS_KEPT: usize = 4;

/// How far a token's last use may run ahead of the token file. Authentication
/// runs on every request, and writing the file syncs it to disk.
const LAST_USE_SAVE_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// A stored token record.
#[allow(dead_code)]
pub struct TokenRecord {
    pub id: String,
    pub token_hmac: Vec<u8>,
    pub created_at: SystemTime,
    pub last_use: Mutex<LastUse>,
    /// See [`PersistedToken::name`].
    pub name: Option<String>,
    /// See [`PersistedToken::local_desktop`].
    pub local_desktop: bool,
    /// See [`PersistedToken::pairing_id`].
    pub pairing_id: Option<String>,
    /// Whether the file has held this record.
    in_file: bool,
}

impl TokenRecord {
    /// The id its device is listed under and removed by.
    fn device_id(&self) -> &str {
        self.pairing_id.as_deref().unwrap_or(&self.id)
    }

    fn is_expired(&self, now: SystemTime) -> bool {
        now.duration_since(self.created_at).unwrap_or(Duration::MAX)
            >= Duration::from_secs(TOKEN_TTL_SECS)
    }
}

/// When a token last authenticated; `None` when that is not known.
#[derive(Clone, Copy, Default)]
pub struct LastUse {
    at: Option<SystemTime>,
    /// The value the token file holds, or is about to.
    saved: Option<SystemTime>,
}

impl LastUse {
    fn save_due(&self, now: SystemTime) -> bool {
        self.saved.is_none_or(|saved| {
            now.duration_since(saved)
                .is_ok_and(|age| age >= LAST_USE_SAVE_INTERVAL)
        })
    }
}

/// Rate limiter state for pairing attempts.
struct RateLimiter {
    /// Per-IP attempt timestamps (IP -> list of attempt times)
    per_ip: HashMap<IpAddr, Vec<Instant>>,
    /// Global attempt timestamps
    global: Vec<Instant>,
}

impl RateLimiter {
    fn new() -> Self {
        Self {
            per_ip: HashMap::new(),
            global: Vec::new(),
        }
    }

    /// Check if a pairing attempt from this IP should be rate-limited.
    /// Returns Ok(()) if allowed, Err(()) if rate-limited.
    fn check(&mut self, ip: IpAddr) -> Result<(), ()> {
        let now = Instant::now();
        let window = Duration::from_secs(60);

        // Prune old entries
        self.global.retain(|t| now.duration_since(*t) < window);

        // Prune all per-IP entries and remove IPs with no recent attempts
        self.per_ip.retain(|_, attempts| {
            attempts.retain(|t| now.duration_since(*t) < window);
            !attempts.is_empty()
        });

        let ip_attempts = self.per_ip.entry(ip).or_default();

        // Check global limit: 30/min
        if self.global.len() >= 30 {
            return Err(());
        }

        // Check per-IP limit: 5/min
        if ip_attempts.len() >= 5 {
            return Err(());
        }

        // Record attempt
        self.global.push(now);
        ip_attempts.push(now);

        Ok(())
    }
}

/// Manages pairing codes, token validation, and rate limiting.
pub struct AuthStore {
    inner: Mutex<AuthStoreInner>,
    tokens_path: PathBuf,
    pair_code_path: PathBuf,
    /// Bumped whenever a stored token stops being usable, so connections that
    /// authenticated with one can notice and drop themselves.
    revocations: tokio::sync::watch::Sender<u64>,
}

/// The token identity behind an established connection. Kept so revocation and
/// expiry can end the connection, not just refuse the next handshake.
#[derive(Clone, Debug)]
pub struct AuthSession {
    pub token_id: String,
    pub expires_at: SystemTime,
}

#[derive(Debug)]
enum TokenLoadError {
    Read(std::io::Error),
    Parse(serde_json::Error),
}

impl std::fmt::Display for TokenLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(e) => write!(f, "read failed: {e}"),
            Self::Parse(e) => write!(f, "parse failed: {e}"),
        }
    }
}

struct AuthStoreInner {
    /// HMAC key (app secret), 32 bytes
    app_secret: Vec<u8>,
    /// Current pairing code (base32, 8 chars with dash e.g. "K7M2-9QFP")
    current_code: Option<String>,
    /// When the current code was generated
    code_created_at: Instant,
    /// Stored token records (HMAC digests only)
    tokens: Vec<TokenRecord>,
    /// Revoked token and pairing ids the file still holds, because removing them
    /// failed.
    unsaved_revocations: Vec<String>,
    /// Rate limiter for pairing
    rate_limiter: RateLimiter,
}

impl Default for AuthStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthStore {
    /// Create a new AuthStore, loading or generating the app secret.
    /// Previously issued tokens are loaded from disk so clients survive restarts.
    pub fn new() -> Self {
        Self::open_in(&okena_workspace::persistence::config_dir())
    }

    /// [`AuthStore::new`] in an explicit config dir (testable core).
    pub(crate) fn open_in(dir: &std::path::Path) -> Self {
        let app_secret = load_or_create_secret(dir);
        let t_path = dir.join("remote_tokens.json");
        let tokens = match load_tokens_from(&t_path) {
            Ok(tokens) => tokens,
            Err(TokenLoadError::Read(e)) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                log::warn!("Failed to load remote_tokens.json: {}", e);
                Vec::new()
            }
        };

        Self {
            inner: Mutex::new(AuthStoreInner {
                app_secret,
                current_code: None,
                code_created_at: Instant::now(),
                tokens,
                unsaved_revocations: Vec::new(),
                rate_limiter: RateLimiter::new(),
            }),
            tokens_path: t_path,
            pair_code_path: dir.join("pair_code"),
            revocations: tokio::sync::watch::channel(0).0,
        }
    }

    /// Create an AuthStore with a given secret and isolated temp directory (for testing).
    #[cfg(test)]
    pub(crate) fn with_secret(secret: Vec<u8>) -> Self {
        let test_dir = std::env::temp_dir().join(format!(
            "okena-auth-test-{:?}-{}",
            std::thread::current().id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&test_dir).expect("create test temp dir");
        Self {
            inner: Mutex::new(AuthStoreInner {
                app_secret: secret,
                current_code: None,
                code_created_at: Instant::now(),
                tokens: Vec::new(),
                unsaved_revocations: Vec::new(),
                rate_limiter: RateLimiter::new(),
            }),
            tokens_path: test_dir.join("remote_tokens.json"),
            pair_code_path: test_dir.join("pair_code"),
            revocations: tokio::sync::watch::channel(0).0,
        }
    }

    /// Generate a new pairing code (or return the current one if still valid).
    /// Code format: "XXXX-XXXX" using base32 chars, 60s TTL.
    pub fn get_or_create_code(&self) -> String {
        let mut inner = self.inner.lock();
        let now = Instant::now();

        // Return existing code if still valid (60s TTL)
        if let Some(ref code) = inner.current_code
            && now.duration_since(inner.code_created_at) < Duration::from_secs(60)
        {
            return code.clone();
        }

        // Generate new code
        let code = generate_pairing_code();
        inner.current_code = Some(code.clone());
        inner.code_created_at = now;
        code
    }

    /// Generate a fresh pairing code unconditionally (for explicit pairing dialog).
    pub fn generate_fresh_code(&self) -> String {
        let mut inner = self.inner.lock();
        let code = generate_pairing_code();
        inner.current_code = Some(code.clone());
        inner.code_created_at = Instant::now();
        code
    }

    /// Invalidate the current pairing code (called when pairing dialog closes).
    pub fn invalidate_code(&self) {
        let mut inner = self.inner.lock();
        inner.current_code = None;
    }

    /// Returns seconds remaining for the current code, or 0 if no code/expired.
    pub fn code_remaining_secs(&self) -> u64 {
        let inner = self.inner.lock();
        match &inner.current_code {
            Some(_) => {
                let elapsed = Instant::now()
                    .duration_since(inner.code_created_at)
                    .as_secs();
                60u64.saturating_sub(elapsed)
            }
            None => 0,
        }
    }

    /// Attempt to pair with a code. Returns a bearer token on success. `name`
    /// is only shown in the device list.
    pub fn try_pair(
        &self,
        code: &str,
        ip: IpAddr,
        name: Option<String>,
    ) -> Result<String, PairError> {
        let mut inner = self.inner.lock();

        // Rate limit check
        if inner.rate_limiter.check(ip).is_err() {
            return Err(PairError::RateLimited);
        }

        // Validate code — try in-memory first, then file-based fallback
        let in_memory_valid = match &inner.current_code {
            Some(current) => {
                let now = Instant::now();
                let not_expired =
                    now.duration_since(inner.code_created_at) < Duration::from_secs(60);
                not_expired && constant_time_eq(current.as_bytes(), code.as_bytes())
            }
            None => false,
        };

        let file_valid = if !in_memory_valid {
            check_file_pair_code(code, &self.pair_code_path)
        } else {
            false
        };

        if !in_memory_valid && !file_valid {
            return Err(PairError::InvalidCode);
        }

        // Generate token (32 random bytes, base64url encoded)
        let mut token_bytes = [0u8; 32];
        rand::thread_rng().fill(&mut token_bytes);
        let token = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            token_bytes,
        );

        // Store HMAC of the token
        let token_hmac = compute_hmac(&inner.app_secret, token.as_bytes());
        let now = SystemTime::now();
        let record = TokenRecord {
            id: uuid::Uuid::new_v4().to_string(),
            token_hmac,
            created_at: now,
            last_use: Mutex::new(LastUse {
                at: Some(now),
                saved: Some(now),
            }),
            name,
            local_desktop: false,
            pairing_id: Some(new_pairing_id()),
            in_file: false,
        };
        let evicted = self.store_token(&mut inner, record);

        // Invalidate the code that was used
        if in_memory_valid {
            inner.current_code = None;
        }
        if file_valid {
            let _ = std::fs::remove_file(&self.pair_code_path);
        }

        drop(inner);
        if evicted {
            self.note_revocation();
        }

        Ok(token)
    }

    /// Validate a bearer token. Returns true if valid and not expired.
    pub fn validate_token(&self, token: &str) -> bool {
        self.authenticate(token).is_some()
    }

    /// Validate a bearer token and return the identity behind it.
    pub fn authenticate(&self, token: &str) -> Option<AuthSession> {
        self.authenticate_watched(token).1
    }

    /// Authenticate and take the revocation receiver under the *same* lock.
    /// Subscribing afterwards would mark a revocation that landed in between as
    /// already seen, and the connection it authorized would never learn of it.
    pub fn authenticate_watched(
        &self,
        token: &str,
    ) -> (tokio::sync::watch::Receiver<u64>, Option<AuthSession>) {
        let now = SystemTime::now();
        let inner = self.inner.lock();
        let revocations = self.revocations.subscribe();
        let session = authenticate_locked(&inner, token, now);
        drop(inner);

        // Outside the lock: the write syncs to disk.
        if let Some((session, true)) = &session {
            self.save_last_use(&session.token_id, now);
        }
        (revocations, session.map(|(session, _)| session))
    }

    fn save_last_use(&self, id: &str, used_at: SystemTime) {
        match save_last_use(&self.tokens_path, id, used_at) {
            Ok(()) => {}
            // Another process is writing the file; let the next use retry.
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let inner = self.inner.lock();
                if let Some(record) = inner.tokens.iter().find(|record| record.id == id) {
                    record.last_use.lock().saved = None;
                }
            }
            Err(error) => log::warn!("Failed to save a token's last use: {error}"),
        }
    }

    /// Whether the token an established connection authenticated with is still
    /// stored and unexpired.
    pub fn session_is_live(&self, session: &AuthSession) -> bool {
        if SystemTime::now() >= session.expires_at {
            return false;
        }
        let inner = self.inner.lock();
        inner
            .tokens
            .iter()
            .any(|record| record.id == session.token_id)
    }

    /// Fires whenever a stored token stops being usable — revoked, reloaded
    /// away, or evicted. Subscribers re-check their own session.
    pub fn subscribe_revocations(&self) -> tokio::sync::watch::Receiver<u64> {
        self.revocations.subscribe()
    }

    /// Add a token to memory and to the file. Returns whether an old one was
    /// evicted.
    fn store_token(&self, inner: &mut AuthStoreInner, record: TokenRecord) -> bool {
        // An expired record must not count against the limit. Unlike `is_expired`,
        // this keeps one from the future: the clock may have stepped back.
        let now = SystemTime::now();
        inner.tokens.retain(|token| {
            now.duration_since(token.created_at)
                .map_or(true, |age| age < Duration::from_secs(TOKEN_TTL_SECS))
        });
        inner.tokens.push(record);
        let evicted = evict_over_limit(
            &mut inner.tokens,
            |token| token.local_desktop,
            TokenRecord::device_id,
        );
        self.save_pending(inner);
        evicted
    }

    /// Bring the file up to date with the revocations and tokens it misses, also
    /// those an earlier write failed on. Writes no other token: one that was
    /// removed from the file must not come back.
    fn save_pending(&self, inner: &mut AuthStoreInner) {
        if !inner.unsaved_revocations.is_empty() {
            match remove_persisted_tokens(&self.tokens_path, &inner.unsaved_revocations) {
                Ok(()) => inner.unsaved_revocations.clear(),
                Err(error) => log::error!("Failed to persist token revocation: {error}"),
            }
        }
        for record in inner.tokens.iter_mut().filter(|record| !record.in_file) {
            match append_persisted_token(&self.tokens_path, persisted_token(record)) {
                Ok(()) => record.in_file = true,
                Err(error) => {
                    log::error!("Failed to save a token to remote_tokens.json: {error}");
                    return;
                }
            }
        }
    }

    fn note_revocation(&self) {
        self.revocations.send_modify(|epoch| *epoch += 1);
    }

    /// List the paired devices, one entry per pairing, except the local desktop.
    /// An entry spans the device's valid tokens: created with the oldest,
    /// expiring with the newest, named by the newest that has a name.
    pub fn list_tokens(&self) -> Vec<TokenInfo> {
        let inner = self.inner.lock();
        let now = SystemTime::now();
        let mut devices: Vec<TokenInfo> = Vec::new();
        for record in &inner.tokens {
            if record.local_desktop || record.is_expired(now) {
                continue;
            }
            let created_at = unix_secs(record.created_at);
            let expires_at = created_at + TOKEN_TTL_SECS;
            let last_used_at = record.last_use.lock().at.map(unix_secs);
            let id = record.device_id();
            if let Some(device) = devices.iter_mut().find(|device| device.id == id) {
                device.created_at = device.created_at.min(created_at);
                device.expires_at = device.expires_at.max(expires_at);
                device.last_used_at = device.last_used_at.max(last_used_at);
                // Tokens are kept oldest first.
                if record.name.is_some() {
                    device.name = record.name.clone();
                }
            } else {
                devices.push(TokenInfo {
                    id: id.to_string(),
                    created_at,
                    last_used_at,
                    expires_at,
                    name: record.name.clone(),
                });
            }
        }
        devices
    }

    /// Remove a paired device: revoke every token of its pairing. `id` is the
    /// listed id, or the id of any one of its tokens. Repeating it retries a
    /// removal that was not saved.
    pub fn revoke_token(&self, id: &str) -> Revocation {
        let mut inner = self.inner.lock();
        let Some(device_id) = inner
            .tokens
            .iter()
            .find(|record| record.id == id || record.device_id() == id)
            .map(|record| record.device_id().to_string())
        else {
            if !inner
                .unsaved_revocations
                .iter()
                .any(|unsaved| unsaved == id)
            {
                return Revocation::NotFound;
            }
            self.save_pending(&mut inner);
            return Revocation::of_pending(&inner);
        };
        let (revoked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut inner.tokens)
            .into_iter()
            .partition(|record| record.device_id() == device_id);
        inner.tokens = kept;
        // The pairing id catches tokens only the file holds, the token ids those
        // an older version rewrote without it.
        inner
            .unsaved_revocations
            .extend(revoked.into_iter().map(|record| record.id));
        inner.unsaved_revocations.push(device_id);
        self.save_pending(&mut inner);
        let outcome = Revocation::of_pending(&inner);
        drop(inner);
        self.note_revocation();
        outcome
    }

    /// Reload tokens from disk, replacing the in-memory token list.
    /// Called after external tools (e.g. CLI) write new tokens to `remote_tokens.json`.
    pub fn reload_tokens(&self) -> bool {
        // Held across the read: a token revoked between the read and the swap
        // would otherwise come back.
        let mut inner = self.inner.lock();
        self.save_pending(&mut inner);
        let mut tokens = match load_tokens_from(&self.tokens_path) {
            Ok(tokens) => tokens,
            Err(e) => {
                log::warn!("Failed to reload remote_tokens.json: {}", e);
                return false;
            }
        };
        tokens.retain(|token| {
            !is_revoked(
                &inner.unsaved_revocations,
                &token.id,
                token.pairing_id.as_deref(),
            )
        });
        for token in &mut tokens {
            if let Some(known) = inner
                .tokens
                .iter()
                .find(|known| known.id == token.id && known.token_hmac == token.token_hmac)
            {
                let last_use = token.last_use.get_mut();
                last_use.at = last_use.at.max(known.last_use.lock().at);
                // An older CLI drops these fields when it adds its own token.
                let marked = known.local_desktop && !token.local_desktop;
                let named = known.name.is_some() && token.name.is_none();
                let paired = known.pairing_id.is_some() && token.pairing_id.is_none();
                if marked || named || paired {
                    token.local_desktop = known.local_desktop;
                    token.name = known.name.clone();
                    token.pairing_id = known.pairing_id.clone();
                    if let Err(error) =
                        update_persisted_token(&self.tokens_path, persisted_token(token))
                    {
                        log::warn!("Failed to restore a token's mark or name: {error}");
                    }
                }
            }
        }
        inner.tokens = tokens;
        drop(inner);
        self.note_revocation();
        true
    }

    /// Refresh a valid token: validate the current token, generate a new one,
    /// and keep both valid until their respective expiry times.
    ///
    /// A local desktop token refreshed from this host stays one; for any other
    /// caller the new token is a listed device of its own. Every other refresh
    /// stays in its pairing; a token without one gets none.
    ///
    /// `name` is only shown in the device list; without one the device keeps
    /// its latest.
    pub fn refresh_token(
        &self,
        current_token: &str,
        from_this_host: bool,
        name: Option<String>,
    ) -> Result<String, &'static str> {
        let mut inner = self.inner.lock();
        let candidate_hmac = compute_hmac(&inner.app_secret, current_token.as_bytes());
        let now = SystemTime::now();

        // Validate the current token
        let current = inner.tokens.iter().find(|record| {
            constant_time_eq(&record.token_hmac, &candidate_hmac) && !record.is_expired(now)
        });
        let Some(current) = current else {
            return Err("invalid or expired token");
        };
        let local_desktop = current.local_desktop && from_this_host;
        // Not just the current token's: another refresh of it may have brought a
        // newer label.
        let name = name.or_else(|| {
            let device_id = current.device_id();
            let mut newest_first = inner.tokens.iter().rev();
            newest_first
                .find(|token| token.device_id() == device_id && token.name.is_some())
                .and_then(|token| token.name.clone())
        });
        let pairing_id = if current.local_desktop && !from_this_host {
            Some(new_pairing_id())
        } else {
            current.pairing_id.clone()
        };

        // Generate a new token
        let mut token_bytes = [0u8; 32];
        rand::thread_rng().fill(&mut token_bytes);
        let new_token = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            token_bytes,
        );

        // Store HMAC of the new token (old token remains valid until its own expiry)
        let new_hmac = compute_hmac(&inner.app_secret, new_token.as_bytes());
        let record = TokenRecord {
            id: uuid::Uuid::new_v4().to_string(),
            token_hmac: new_hmac,
            created_at: now,
            last_use: Mutex::new(LastUse {
                at: Some(now),
                saved: Some(now),
            }),
            name,
            local_desktop,
            pairing_id,
            in_file: false,
        };
        let evicted = self.store_token(&mut inner, record);

        drop(inner);
        if evicted {
            self.note_revocation();
        }

        Ok(new_token)
    }
}

/// What came of removing a device.
#[derive(Debug, PartialEq, Eq)]
pub enum Revocation {
    Revoked,
    /// Refused from now on, but the file still holds it, so a restart would let
    /// it back in. Pairings, refreshes, reloads and removals retry the write.
    NotSaved,
    NotFound,
}

impl Revocation {
    fn of_pending(inner: &AuthStoreInner) -> Self {
        if inner.unsaved_revocations.is_empty() {
            Self::Revoked
        } else {
            Self::NotSaved
        }
    }
}

/// A paired device, safe to expose to clients.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TokenInfo {
    pub id: String,
    pub created_at: u64,
    /// `None` when unknown, sent as 0: desktops up to 0.48.2 require a number
    /// and would refuse the whole list.
    #[serde(with = "zero_when_unknown")]
    pub last_used_at: Option<u64>,
    pub expires_at: u64,
    pub name: Option<String>,
}

mod zero_when_unknown {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<u64>, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_u64(value.unwrap_or(0))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<u64>, D::Error> {
        Ok(Some(u64::deserialize(from)?).filter(|at| *at != 0))
    }
}

/// Pairing errors.
#[derive(Debug)]
pub enum PairError {
    InvalidCode,
    RateLimited,
}

/// Check a pairing code against the file-based code written by `okena pair` CLI.
/// Returns true if the file exists, was modified within 60s, and the code matches.
fn check_file_pair_code(code: &str, path: &std::path::Path) -> bool {
    let metadata = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };

    // Check mtime is within 60s
    let modified = match metadata.modified() {
        Ok(t) => t,
        Err(_) => return false,
    };
    let age = std::time::SystemTime::now()
        .duration_since(modified)
        .unwrap_or(Duration::from_secs(u64::MAX));
    if age > Duration::from_secs(60) {
        return false;
    }

    let file_code = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return false,
    };

    constant_time_eq(file_code.trim().as_bytes(), code.as_bytes())
}

/// The session behind `token`, and whether its last use is due to be saved
/// (then recorded as saved, so that one caller does it).
fn authenticate_locked(
    inner: &AuthStoreInner,
    token: &str,
    now: SystemTime,
) -> Option<(AuthSession, bool)> {
    let candidate_hmac = compute_hmac(&inner.app_secret, token.as_bytes());
    let record = inner
        .tokens
        .iter()
        .find(|record| constant_time_eq(&record.token_hmac, &candidate_hmac))?;
    if record.is_expired(now) {
        return None;
    }

    let mut last_use = record.last_use.lock();
    last_use.at = Some(now);
    let save = last_use.save_due(now);
    if save {
        last_use.saved = Some(now);
    }
    let session = AuthSession {
        token_id: record.id.clone(),
        expires_at: record.created_at + Duration::from_secs(TOKEN_TTL_SECS),
    };
    Some((session, save))
}

/// Compute HMAC-SHA256.
pub fn compute_hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    #[allow(
        clippy::expect_used,
        reason = "HMAC-SHA256 accepts any key length; new_from_slice is infallible in practice"
    )]
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC key length is always valid");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Constant-time comparison using the `subtle` crate.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    if a.len() != b.len() {
        return false;
    }
    a.ct_eq(b).into()
}

/// Path to the file-based pairing code (written by `okena pair` CLI).
pub fn pair_code_path() -> std::path::PathBuf {
    okena_workspace::persistence::config_dir().join("pair_code")
}

/// Generate a pairing code: "XXXX-XXXX" from base32 alphabet (A-Z, 2-7).
pub fn generate_pairing_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut rng = rand::thread_rng();
    let mut code = String::with_capacity(9);

    for i in 0..8 {
        if i == 4 {
            code.push('-');
        }
        let idx = rng.gen_range(0..ALPHABET.len());
        code.push(ALPHABET[idx] as char);
    }

    code
}

pub(crate) fn new_pairing_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn generate_secret() -> Vec<u8> {
    let mut secret = vec![0u8; 32];
    rand::thread_rng().fill(&mut secret[..]);
    secret
}

fn load_or_create_secret_at(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock_path = path.with_extension("lock");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    FileExt::lock_exclusive(&lock)?;

    if let Ok(data) = std::fs::read(path) {
        if data.len() == 32 {
            return Ok(data);
        }
        log::warn!("Invalid remote_secret file (wrong size), regenerating");
    }

    let secret = generate_secret();
    {
        use std::io::Write;
        let tmp_path = path.with_extension("tmp");
        {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(&secret)?;
            file.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
        }
        std::fs::rename(tmp_path, path)?;
    }

    Ok(secret)
}

pub(crate) fn load_or_create_secret_in(dir: &std::path::Path) -> std::io::Result<Vec<u8>> {
    load_or_create_secret_at(&dir.join("remote_secret"))
}

/// Load existing app secret or generate a new one.
fn load_or_create_secret(dir: &std::path::Path) -> Vec<u8> {
    match load_or_create_secret_in(dir) {
        Ok(secret) => secret,
        Err(e) => {
            log::error!("Failed to write remote_secret: {}", e);
            generate_secret()
        }
    }
}

/// Serializable representation of a token record for disk persistence.
#[derive(Serialize, Deserialize)]
pub struct PersistedToken {
    pub id: String,
    /// Base64-encoded HMAC digest.
    pub token_hmac: String,
    /// Unix timestamp (seconds since epoch).
    pub created_at: u64,
    /// Unix timestamp of the last known use. Absent in files written before it
    /// was recorded and for a token not used yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<u64>,
    /// The desktop minted this token for its own connection to the daemon on
    /// this host, so it is not a paired device. Absent means a paired device.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_desktop: bool,
    /// What the client said it is when it paired or last refreshed, e.g.
    /// `Mobile · Android 15`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Shared by all tokens of one paired device: set when it pairs, carried
    /// over by a refresh. Absent for a device paired before it was recorded,
    /// whose tokens each count as a device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_id: Option<String>,
}

fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn persisted_token(record: &TokenRecord) -> PersistedToken {
    PersistedToken {
        id: record.id.clone(),
        token_hmac: base64::engine::general_purpose::STANDARD.encode(&record.token_hmac),
        created_at: unix_secs(record.created_at),
        last_used_at: record.last_use.lock().at.map(unix_secs),
        local_desktop: record.local_desktop,
        name: record.name.clone(),
        pairing_id: record.pairing_id.clone(),
    }
}

/// Drop tokens over [`MAX_TOKENS`], given oldest first: the desktop's surplus over
/// [`DESKTOP_TOKENS_KEPT`], then the oldest of the device with the most, so that
/// one device's refreshes cannot sign another out. Returns whether any went.
fn evict_over_limit<T>(
    tokens: &mut Vec<T>,
    local_desktop: impl Fn(&T) -> bool,
    device_id: impl Fn(&T) -> &str,
) -> bool {
    let mut evicted = false;
    while tokens.len() > MAX_TOKENS {
        let mut desktop = (0..tokens.len()).filter(|&index| local_desktop(&tokens[index]));
        let oldest_desktop = desktop.next();
        let surplus = desktop.count() >= DESKTOP_TOKENS_KEPT;
        let index = oldest_desktop.filter(|_| surplus).unwrap_or_else(|| {
            let mut per_device: HashMap<&str, usize> = HashMap::new();
            for token in tokens.iter() {
                *per_device.entry(device_id(token)).or_default() += 1;
            }
            let most = per_device.values().max();
            tokens
                .iter()
                .position(|token| per_device.get(device_id(token)) == most)
                .unwrap_or(0)
        });
        tokens.remove(index);
        evicted = true;
    }
    evicted
}

fn open_tokens_lock(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock_path = path.with_extension("lock");
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
}

fn lock_tokens_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let file = open_tokens_lock(path)?;
    FileExt::lock_exclusive(&file)?;
    Ok(file)
}

fn load_persisted_unlocked(path: &std::path::Path) -> Result<Vec<PersistedToken>, TokenLoadError> {
    let data = std::fs::read_to_string(path).map_err(TokenLoadError::Read)?;
    serde_json::from_str(&data).map_err(TokenLoadError::Parse)
}

fn normalize_persisted_tokens(tokens: &mut Vec<PersistedToken>) {
    let cutoff = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_sub(TOKEN_TTL_SECS);
    tokens.retain(|token| token.created_at > cutoff);
    let mut index = 0;
    while index < tokens.len() {
        if tokens[index + 1..]
            .iter()
            .any(|later| later.id == tokens[index].id)
        {
            tokens.remove(index);
        } else {
            index += 1;
        }
    }
    // Kept in the order they were issued, like in memory: `created_at` misleads
    // after the clock stepped back.
    evict_over_limit(
        tokens,
        |token| token.local_desktop,
        |token| token.pairing_id.as_deref().unwrap_or(&token.id),
    );
}

fn write_persisted_unlocked(
    path: &std::path::Path,
    tokens: &[PersistedToken],
) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(tokens).map_err(std::io::Error::other)?;
    let tmp_path = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(&json)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    std::fs::rename(tmp_path, path)
}

pub(crate) fn append_persisted_token(
    path: &std::path::Path,
    token: PersistedToken,
) -> std::io::Result<()> {
    let _guard = lock_tokens_file(path)?;
    let mut tokens = match load_persisted_unlocked(path) {
        Ok(tokens) => tokens,
        Err(TokenLoadError::Read(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Vec::new()
        }
        Err(error) => return Err(std::io::Error::other(error.to_string())),
    };
    tokens.push(token);
    normalize_persisted_tokens(&mut tokens);
    write_persisted_unlocked(path, &tokens)
}

/// Whether `revoked` names the token or its pairing.
fn is_revoked(revoked: &[String], id: &str, pairing_id: Option<&str>) -> bool {
    revoked
        .iter()
        .any(|revoked| revoked == id || Some(revoked.as_str()) == pairing_id)
}

fn remove_persisted_tokens(path: &std::path::Path, revoked: &[String]) -> std::io::Result<()> {
    let _guard = lock_tokens_file(path)?;
    let mut tokens = match load_persisted_unlocked(path) {
        Ok(tokens) => tokens,
        Err(TokenLoadError::Read(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Vec::new()
        }
        Err(error) => return Err(std::io::Error::other(error.to_string())),
    };
    tokens.retain(|token| !is_revoked(revoked, &token.id, token.pairing_id.as_deref()));
    normalize_persisted_tokens(&mut tokens);
    write_persisted_unlocked(path, &tokens)
}

/// Replace a token's entry in the file, if it still holds the same credential.
fn update_persisted_token(path: &std::path::Path, token: PersistedToken) -> std::io::Result<()> {
    let _guard = lock_tokens_file(path)?;
    let mut tokens =
        load_persisted_unlocked(path).map_err(|error| std::io::Error::other(error.to_string()))?;
    let Some(existing) = tokens
        .iter_mut()
        .find(|existing| existing.id == token.id && existing.token_hmac == token.token_hmac)
    else {
        return Ok(());
    };
    *existing = token;
    write_persisted_unlocked(path, &tokens)
}

/// Record a token's last use in the file. Updates an existing entry only, so it
/// can never bring back a removed token. Fails with `WouldBlock` instead of
/// waiting while another process holds the file.
fn save_last_use(path: &std::path::Path, id: &str, used_at: SystemTime) -> std::io::Result<()> {
    let guard = open_tokens_lock(path)?;
    FileExt::try_lock_exclusive(&guard).map_err(|error| {
        if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
            std::io::ErrorKind::WouldBlock.into()
        } else {
            error
        }
    })?;
    let mut tokens =
        load_persisted_unlocked(path).map_err(|error| std::io::Error::other(error.to_string()))?;
    let Some(token) = tokens.iter_mut().find(|token| token.id == id) else {
        return Ok(());
    };
    token.last_used_at = Some(unix_secs(used_at));
    write_persisted_unlocked(path, &tokens)
}

/// Load token records from disk, filtering out expired tokens.
fn load_tokens_from(path: &std::path::Path) -> Result<Vec<TokenRecord>, TokenLoadError> {
    let _guard = lock_tokens_file(path).map_err(TokenLoadError::Read)?;
    let persisted = load_persisted_unlocked(path)?;

    let now = SystemTime::now();
    Ok(persisted
        .into_iter()
        .filter_map(|p| {
            let hmac_bytes = base64::engine::general_purpose::STANDARD
                .decode(&p.token_hmac)
                .ok()?;
            let created_at = SystemTime::UNIX_EPOCH + Duration::from_secs(p.created_at);
            // Filter out expired tokens
            let age = now.duration_since(created_at).unwrap_or(Duration::MAX);
            if age >= Duration::from_secs(TOKEN_TTL_SECS) {
                return None;
            }
            let last_used_at = p
                .last_used_at
                .and_then(|secs| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
            Some(TokenRecord {
                id: p.id,
                token_hmac: hmac_bytes,
                created_at,
                last_use: Mutex::new(LastUse {
                    at: last_used_at,
                    saved: last_used_at,
                }),
                name: p.name,
                local_desktop: p.local_desktop,
                pairing_id: p.pairing_id,
                in_file: true,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn test_store() -> AuthStore {
        AuthStore::with_secret(vec![42u8; 32])
    }

    fn test_ip() -> IpAddr {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }

    /// Helper: pair and return a valid token.
    fn pair_token(store: &AuthStore) -> String {
        let code = store.get_or_create_code();
        store
            .try_pair(&code, test_ip(), None)
            .expect("pairing should succeed")
    }

    #[test]
    fn authenticate_reports_the_identity_behind_a_token() {
        let store = test_store();
        let token = pair_token(&store);

        let session = store
            .authenticate(&token)
            .expect("a freshly paired token authenticates");
        assert!(store.session_is_live(&session));
        assert_eq!(store.inner.lock().tokens[0].id, session.token_id);
    }

    /// The handshake takes its receiver and its session together, so a
    /// revocation racing the rest of the handshake still reaches the stream.
    #[test]
    fn a_revocation_after_the_watched_handshake_still_reaches_the_stream() {
        let store = test_store();
        let token = pair_token(&store);

        let (revocations, session) = store.authenticate_watched(&token);
        let session = session.expect("token authenticates");
        assert_eq!(store.revoke_token(&session.token_id), Revocation::Revoked);

        assert!(
            revocations
                .has_changed()
                .expect("sender outlives the stream"),
            "the receiver taken during the handshake must observe the revocation"
        );
        assert!(!store.session_is_live(&session));
    }

    #[test]
    fn revoking_a_token_kills_its_established_session() {
        let store = test_store();
        let token = pair_token(&store);
        let session = store.authenticate(&token).expect("token authenticates");
        let revocations = store.subscribe_revocations();

        assert_eq!(store.revoke_token(&session.token_id), Revocation::Revoked);

        assert!(revocations.has_changed().unwrap_or(false));
        assert!(
            !store.session_is_live(&session),
            "a revoked token must not keep an established connection alive"
        );
    }

    #[test]
    fn reloading_tokens_kills_sessions_the_new_file_dropped() {
        let store = test_store();
        let token = pair_token(&store);
        let session = store.authenticate(&token).expect("token authenticates");
        let revocations = store.subscribe_revocations();

        std::fs::write(&store.tokens_path, "[]").expect("write an empty token file");
        assert!(store.reload_tokens());

        assert!(revocations.has_changed().unwrap_or(false));
        assert!(!store.session_is_live(&session));
    }

    #[test]
    fn an_expired_session_is_not_live_even_while_stored() {
        let store = test_store();
        let token = pair_token(&store);
        let mut session = store.authenticate(&token).expect("token authenticates");

        session.expires_at = SystemTime::now() - Duration::from_secs(1);

        assert!(!store.session_is_live(&session));
    }

    #[test]
    fn refresh_valid_token_returns_new_different_token() {
        let store = test_store();
        let original = pair_token(&store);

        let refreshed = store
            .refresh_token(&original, true, None)
            .expect("refresh should succeed");
        assert_ne!(
            original, refreshed,
            "refreshed token should differ from original"
        );
    }

    #[test]
    fn refresh_invalid_token_returns_err() {
        let store = test_store();
        let result = store.refresh_token("totally-bogus-token", true, None);
        assert!(result.is_err(), "refreshing invalid token should fail");
    }

    #[test]
    fn both_tokens_valid_after_refresh() {
        let store = test_store();
        let original = pair_token(&store);

        let refreshed = store
            .refresh_token(&original, true, None)
            .expect("refresh should succeed");

        assert!(
            store.validate_token(&original),
            "original token should still be valid"
        );
        assert!(
            store.validate_token(&refreshed),
            "refreshed token should be valid"
        );
    }

    #[test]
    fn file_based_pair_succeeds_and_deletes_file() {
        let store = test_store();
        let code = generate_pairing_code();

        // Write code to the store's isolated pair_code_path
        std::fs::write(&store.pair_code_path, &code).expect("write pair_code");

        let result = store.try_pair(&code, test_ip(), None);
        assert!(result.is_ok(), "file-based pairing should succeed");
        assert!(
            !store.pair_code_path.exists(),
            "pair_code file should be deleted after successful pairing"
        );
    }

    #[test]
    fn no_in_memory_code_and_no_file_returns_invalid() {
        let store = test_store();
        // No in-memory code, no file (temp dir is empty by default)
        let result = store.try_pair("ABCD-EFGH", test_ip(), None);
        assert!(matches!(result, Err(PairError::InvalidCode)));
    }

    #[test]
    fn persisted_tokens_survive_reload() {
        let secret = vec![99u8; 32];

        // Create a store, pair a token (which saves to the store's temp dir)
        let store = AuthStore::with_secret(secret.clone());
        let token = pair_token(&store);
        assert!(store.validate_token(&token));

        // Load tokens back from the same temp path into a fresh store
        let loaded_tokens = load_tokens_from(&store.tokens_path).expect("tokens should load");
        assert!(!loaded_tokens.is_empty(), "tokens should load from disk");

        let store2 = AuthStore {
            inner: Mutex::new(AuthStoreInner {
                app_secret: secret,
                current_code: None,
                code_created_at: Instant::now(),
                tokens: loaded_tokens,
                unsaved_revocations: Vec::new(),
                rate_limiter: RateLimiter::new(),
            }),
            tokens_path: store.tokens_path.clone(),
            pair_code_path: store.pair_code_path.clone(),
            revocations: tokio::sync::watch::channel(0).0,
        };

        assert!(
            store2.validate_token(&token),
            "token should validate against reloaded store"
        );
    }

    #[test]
    fn list_tokens_returns_non_expired() {
        let store = test_store();
        let _token1 = pair_token(&store);
        // Generate a fresh code for second pairing
        let code2 = store.generate_fresh_code();
        let _token2 = store
            .try_pair(&code2, test_ip(), None)
            .expect("second pairing should succeed");

        let tokens = store.list_tokens();
        assert_eq!(tokens.len(), 2, "should list 2 paired tokens");

        // Each token should have valid metadata
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for info in &tokens {
            assert!(!info.id.is_empty());
            assert!(info.created_at <= now);
            assert!(info.last_used_at.is_some_and(|at| at <= now));
            assert!(info.expires_at > now);
        }
    }

    #[test]
    fn revoke_token_removes_by_id() {
        let store = test_store();
        let token1 = pair_token(&store);
        let code2 = store.generate_fresh_code();
        let token2 = store
            .try_pair(&code2, test_ip(), None)
            .expect("second pairing should succeed");

        let tokens = store.list_tokens();
        assert_eq!(tokens.len(), 2);

        // Revoke the first token by ID
        let id_to_revoke = tokens[0].id.clone();
        assert_eq!(store.revoke_token(&id_to_revoke), Revocation::Revoked);

        let remaining = store.list_tokens();
        assert_eq!(remaining.len(), 1, "should have 1 token after revoke");
        assert_ne!(
            remaining[0].id, id_to_revoke,
            "revoked token should be gone"
        );

        // The revoked token should fail validation, the other should pass
        // (We don't know which token maps to which ID, so just verify counts)
        let valid_count = [&token1, &token2]
            .iter()
            .filter(|t| store.validate_token(t))
            .count();
        assert_eq!(valid_count, 1, "exactly one token should still be valid");
    }

    #[test]
    fn revoke_nonexistent_returns_false() {
        let store = test_store();
        assert_eq!(store.revoke_token("nonexistent-id"), Revocation::NotFound);
    }

    #[test]
    fn rate_limiter_prunes_empty_ip_entries() {
        let mut limiter = RateLimiter::new();
        let ip1 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let ip2 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));

        // Record attempts from two IPs
        assert!(limiter.check(ip1).is_ok());
        assert!(limiter.check(ip2).is_ok());
        assert_eq!(limiter.per_ip.len(), 2);

        // Manually expire ip1's timestamps so the next check prunes them
        for t in limiter.per_ip.get_mut(&ip1).unwrap() {
            *t = Instant::now() - Duration::from_secs(120);
        }

        // A check from ip2 triggers pruning; ip1's empty entry should be removed
        assert!(limiter.check(ip2).is_ok());
        assert!(
            !limiter.per_ip.contains_key(&ip1),
            "empty IP entry should be pruned"
        );
        assert!(limiter.per_ip.contains_key(&ip2));
    }

    fn persisted(id: &str, created_at: SystemTime, local_desktop: bool) -> PersistedToken {
        PersistedToken {
            id: id.to_string(),
            token_hmac: base64::engine::general_purpose::STANDARD.encode(id),
            created_at: unix_secs(created_at),
            last_used_at: None,
            local_desktop,
            name: None,
            pairing_id: None,
        }
    }

    #[test]
    fn save_load_round_trip_filters_expired() {
        let store = test_store();
        let now = SystemTime::now();
        let expired = now - Duration::from_secs(TOKEN_TTL_SECS + 1);
        let tokens = [
            persisted("expired", expired, false),
            persisted("valid", now - Duration::from_secs(100), false),
        ];
        write_persisted_unlocked(&store.tokens_path, &tokens).unwrap();

        let loaded = load_tokens_from(&store.tokens_path).expect("tokens should load");

        assert_eq!(loaded.len(), 1, "only non-expired token should survive");
        assert_eq!(loaded[0].id, "valid");
        assert_eq!(loaded[0].token_hmac, b"valid");
    }

    #[test]
    fn reload_tokens_picks_up_externally_written_token() {
        let store = test_store();

        // Pair a token through normal flow
        let token1 = pair_token(&store);
        assert!(store.validate_token(&token1));

        // Simulate an external tool writing a new token directly to disk
        let external_token = "external-test-token-value";
        let external_hmac = compute_hmac(&[42u8; 32], external_token.as_bytes());
        let now_unix = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let persisted = vec![
            // Keep existing tokens by re-reading
            PersistedToken {
                id: "original".into(),
                token_hmac: base64::engine::general_purpose::STANDARD
                    .encode(&store.inner.lock().tokens[0].token_hmac),
                created_at: now_unix,
                last_used_at: None,
                local_desktop: false,
                name: None,
                pairing_id: None,
            },
            PersistedToken {
                id: "external".into(),
                token_hmac: base64::engine::general_purpose::STANDARD.encode(&external_hmac),
                created_at: now_unix,
                last_used_at: None,
                local_desktop: false,
                name: None,
                pairing_id: None,
            },
        ];
        let json = serde_json::to_string(&persisted).unwrap();
        std::fs::write(&store.tokens_path, json).unwrap();

        // Before reload: external token is NOT valid in memory
        assert!(!store.validate_token(external_token));

        // Reload from disk
        assert!(store.reload_tokens());

        // After reload: both tokens are valid
        assert!(
            store.validate_token(&token1),
            "original token should still work"
        );
        assert!(
            store.validate_token(external_token),
            "externally written token should be valid after reload"
        );
    }

    #[test]
    fn daemon_save_preserves_token_minted_by_an_external_process() {
        let store = test_store();
        let _ = pair_token(&store);
        append_persisted_token(
            &store.tokens_path,
            PersistedToken {
                id: "external".to_string(),
                token_hmac: base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
                created_at: SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
                last_used_at: None,
                local_desktop: false,
                name: None,
                pairing_id: None,
            },
        )
        .unwrap();

        let code = store.generate_fresh_code();
        store.try_pair(&code, test_ip(), None).unwrap();
        let persisted = load_persisted_unlocked(&store.tokens_path).unwrap();
        assert!(persisted.iter().any(|token| token.id == "external"));
        assert!(persisted.iter().any(|token| token.id != "external"));
    }

    #[test]
    fn reload_tokens_keeps_existing_tokens_on_parse_error() {
        let store = test_store();
        let token = pair_token(&store);
        assert!(store.validate_token(&token));

        std::fs::write(&store.tokens_path, b"{not valid json").unwrap();

        assert!(!store.reload_tokens());
        assert!(
            store.validate_token(&token),
            "failed reload should not clear in-memory tokens"
        );
    }

    /// Pretend the only token last authenticated `age` ago, in memory and file.
    fn last_used_ago(store: &AuthStore, age: Duration) -> u64 {
        let at = SystemTime::now() - age;
        let inner = store.inner.lock();
        *inner.tokens[0].last_use.lock() = LastUse {
            at: Some(at),
            saved: Some(at),
        };
        write_persisted_unlocked(&store.tokens_path, &[persisted_token(&inner.tokens[0])]).unwrap();
        unix_secs(at)
    }

    fn saved_last_use(store: &AuthStore) -> Option<u64> {
        load_persisted_unlocked(&store.tokens_path).unwrap()[0].last_used_at
    }

    const DAY: Duration = Duration::from_secs(24 * 3600);

    #[test]
    fn loading_tokens_keeps_the_last_use_of_an_idle_token() {
        let store = test_store();
        let _ = pair_token(&store);
        let used_at = last_used_ago(&store, 2 * DAY);

        assert!(store.reload_tokens());
        assert_eq!(store.list_tokens()[0].last_used_at, Some(used_at));

        // A daemon restart has nothing but the file.
        let loaded = load_tokens_from(&store.tokens_path).unwrap();
        assert_eq!(loaded[0].last_use.lock().at.map(unix_secs), Some(used_at));
    }

    #[test]
    fn a_use_is_saved_once_per_interval_and_survives_a_reload() {
        let store = test_store();
        let token = pair_token(&store);
        let old = last_used_ago(&store, 2 * DAY);

        assert!(store.validate_token(&token));
        let saved = saved_last_use(&store).unwrap();
        assert!(saved > old, "the first use after a pause reaches the file");

        let recent = last_used_ago(&store, LAST_USE_SAVE_INTERVAL / 2);
        assert!(store.validate_token(&token));
        assert_eq!(saved_last_use(&store), Some(recent));
        assert!(store.reload_tokens());
        assert!(
            store.list_tokens()[0].last_used_at > Some(recent),
            "a reload keeps a use the file does not have yet"
        );
    }

    #[test]
    fn a_file_without_the_new_fields_keeps_every_client_signed_in() {
        let store = test_store();
        let token = "legacy-token";
        let created_at = unix_secs(SystemTime::now() - DAY);
        let hmac = base64::engine::general_purpose::STANDARD
            .encode(compute_hmac(&[42u8; 32], token.as_bytes()));
        std::fs::write(
            &store.tokens_path,
            format!(r#"[{{"id":"legacy","token_hmac":"{hmac}","created_at":{created_at}}}]"#),
        )
        .unwrap();

        assert!(store.reload_tokens());

        let listed = store.list_tokens();
        assert_eq!(listed.len(), 1, "an unmarked token is a paired device");
        assert_eq!(listed[0].last_used_at, None);
        assert!(store.validate_token(token));
    }

    #[test]
    fn a_refreshed_pairing_stays_listed_wherever_it_is_refreshed_from() {
        let store = test_store();
        let token = pair_token(&store);

        let refreshed = store.refresh_token(&token, true, None).unwrap();
        store.refresh_token(&refreshed, false, None).unwrap();

        assert!(store.reload_tokens());
        assert_eq!(store.list_tokens().len(), 1, "one row per device");
    }

    #[test]
    fn a_refresh_does_not_extend_the_previous_token() {
        let store = test_store();
        let token = pair_token(&store);
        let before = store.authenticate(&token).unwrap().expires_at;

        store.refresh_token(&token, true, None).unwrap();

        assert_eq!(store.authenticate(&token).unwrap().expires_at, before);
    }

    #[test]
    fn saving_a_last_use_never_brings_back_a_removed_token() {
        let store = test_store();
        let token = pair_token(&store);
        let _ = last_used_ago(&store, 2 * DAY);
        std::fs::write(&store.tokens_path, "[]").unwrap();

        assert!(store.validate_token(&token), "still held in memory");

        assert!(
            load_persisted_unlocked(&store.tokens_path)
                .unwrap()
                .is_empty()
        );
        assert!(store.reload_tokens());
        assert!(!store.validate_token(&token));
    }

    /// Authentication must not queue behind another process holding the file.
    #[test]
    fn a_locked_token_file_does_not_block_authentication() {
        let store = test_store();
        let token = pair_token(&store);
        let old = last_used_ago(&store, 2 * DAY);

        let guard = lock_tokens_file(&store.tokens_path).unwrap();
        assert!(store.validate_token(&token));
        assert_eq!(saved_last_use(&store), Some(old));
        drop(guard);

        assert!(store.validate_token(&token));
        assert!(saved_last_use(&store) > Some(old), "the next use retries");
    }

    #[test]
    fn a_revocation_the_file_missed_survives_a_reload() {
        let store = test_store();
        let token = pair_token(&store);
        let id = store.list_tokens()[0].id.clone();
        let blocker = store.tokens_path.with_extension("json.tmp");
        std::fs::create_dir(&blocker).unwrap();

        assert_eq!(store.revoke_token(&id), Revocation::NotSaved);
        assert_eq!(load_tokens_from(&store.tokens_path).unwrap().len(), 1);
        assert!(store.reload_tokens());
        assert!(!store.validate_token(&token), "still not writable");

        std::fs::remove_dir(&blocker).unwrap();
        assert!(store.reload_tokens());
        assert!(!store.validate_token(&token));
        assert!(load_tokens_from(&store.tokens_path).unwrap().is_empty());
    }

    #[test]
    fn a_pairing_does_not_write_a_removed_token_back() {
        let store = test_store();
        let removed = pair_token(&store);
        std::fs::write(&store.tokens_path, "[]").unwrap();

        let code = store.generate_fresh_code();
        let paired = store.try_pair(&code, test_ip(), None).unwrap();

        assert!(store.reload_tokens());
        assert!(!store.validate_token(&removed));
        assert!(store.validate_token(&paired));
    }

    #[test]
    fn desktop_starts_do_not_push_a_paired_device_out() {
        let store = test_store();
        let phone = pair_token(&store);
        for start in 0..MAX_TOKENS + 5 {
            let minted = persisted(&format!("desktop-{start}"), SystemTime::now(), true);
            append_persisted_token(&store.tokens_path, minted).unwrap();
        }

        assert!(store.reload_tokens());

        assert!(store.validate_token(&phone));
        let inner = store.inner.lock();
        assert_eq!(inner.tokens.len(), MAX_TOKENS);
        let newest = format!("desktop-{}", MAX_TOKENS + 4);
        assert!(inner.tokens.iter().any(|token| token.id == newest));
    }

    /// An older CLI rewrites the file without the fields it does not know.
    #[test]
    fn a_file_rewritten_by_an_older_cli_does_not_expose_the_desktop() {
        let store = test_store();
        let mut minted = persisted("desktop", SystemTime::now(), true);
        append_persisted_token(&store.tokens_path, minted).unwrap();
        assert!(store.reload_tokens());

        minted = persisted("desktop", SystemTime::now(), false);
        write_persisted_unlocked(&store.tokens_path, &[minted]).unwrap();
        assert!(store.reload_tokens());

        assert!(store.list_tokens().is_empty());
        assert!(load_tokens_from(&store.tokens_path).unwrap()[0].local_desktop);
    }

    #[test]
    fn restoring_a_label_never_brings_back_a_replaced_credential() {
        let store = test_store();
        let mut replacement = persisted("phone", SystemTime::now(), false);
        replacement.token_hmac = "bmV3".to_string();
        append_persisted_token(&store.tokens_path, replacement).unwrap();

        let mut stale = persisted("phone", SystemTime::now(), false);
        stale.name = Some("Mobile".to_string());
        update_persisted_token(&store.tokens_path, stale).unwrap();

        assert_eq!(
            load_tokens_from(&store.tokens_path).unwrap()[0].token_hmac,
            b"new"
        );
    }

    #[test]
    fn a_new_credential_under_a_known_id_does_not_inherit_its_mark() {
        let store = test_store();
        let desktop = persisted("same-id", SystemTime::now(), true);
        append_persisted_token(&store.tokens_path, desktop).unwrap();
        assert!(store.reload_tokens());

        let mut other = persisted("same-id", SystemTime::now(), false);
        other.token_hmac = "bmV3".to_string();
        write_persisted_unlocked(&store.tokens_path, &[other]).unwrap();
        assert!(store.reload_tokens());

        assert_eq!(store.list_tokens().len(), 1);
    }

    #[test]
    fn an_unknown_last_use_is_a_number_on_the_wire() {
        let info = TokenInfo {
            id: "id".to_string(),
            created_at: 1,
            last_used_at: None,
            expires_at: 2,
            name: None,
        };
        let wire = serde_json::to_value(&info).unwrap();
        assert_eq!(wire["last_used_at"], 0);
        let read: TokenInfo = serde_json::from_value(wire).unwrap();
        assert_eq!(read.last_used_at, None);
    }

    /// Records from 0.48.2 carry no mark, so after an update the running
    /// desktop can hold the only marked one.
    #[test]
    fn a_pairing_into_a_full_store_does_not_sign_the_running_desktop_out() {
        let store = test_store();
        for index in 0..MAX_TOKENS {
            let old = persisted(&format!("old-{index}"), SystemTime::now() - DAY, false);
            append_persisted_token(&store.tokens_path, old).unwrap();
        }
        let mut desktop = persisted("desktop", SystemTime::now(), true);
        desktop.token_hmac = base64::engine::general_purpose::STANDARD
            .encode(compute_hmac(&[42u8; 32], b"desktop-token"));
        append_persisted_token(&store.tokens_path, desktop).unwrap();
        assert!(store.reload_tokens());
        let session = store.authenticate("desktop-token").unwrap();

        let code = store.generate_fresh_code();
        store.try_pair(&code, test_ip(), None).unwrap();

        assert!(store.session_is_live(&session));
        assert!(store.reload_tokens());
        assert!(store.session_is_live(&session));
    }

    #[test]
    fn what_a_failed_write_missed_goes_with_the_next_one() {
        let store = test_store();
        let revoked = pair_token(&store);
        let id = store.list_tokens()[0].id.clone();
        let blocker = store.tokens_path.with_extension("json.tmp");
        std::fs::create_dir(&blocker).unwrap();
        assert_eq!(store.revoke_token(&id), Revocation::NotSaved);
        let unsaved = pair_token(&store);
        std::fs::remove_dir(&blocker).unwrap();

        let code = store.generate_fresh_code();
        let paired = store.try_pair(&code, test_ip(), None).unwrap();

        // What a restarted daemon would load.
        store.inner.lock().tokens = load_tokens_from(&store.tokens_path).unwrap();
        assert!(!store.validate_token(&revoked));
        assert!(store.validate_token(&unsaved));
        assert!(store.validate_token(&paired));
    }

    #[test]
    fn a_later_revocation_also_saves_one_the_file_missed() {
        let store = test_store();
        let tokens = [pair_token(&store), pair_token(&store)];
        let ids: Vec<_> = store.list_tokens().into_iter().map(|t| t.id).collect();
        let blocker = store.tokens_path.with_extension("json.tmp");
        std::fs::create_dir(&blocker).unwrap();
        assert_eq!(store.revoke_token(&ids[0]), Revocation::NotSaved);
        std::fs::remove_dir(&blocker).unwrap();

        assert_eq!(store.revoke_token(&ids[1]), Revocation::Revoked);

        // What a restarted daemon would load.
        store.inner.lock().tokens = load_tokens_from(&store.tokens_path).unwrap();
        assert!(tokens.iter().all(|token| !store.validate_token(token)));
    }

    #[test]
    fn restoring_a_desktop_mark_does_not_bring_a_removed_token_back() {
        let store = test_store();
        let marked = persisted("desktop", SystemTime::now(), true);
        append_persisted_token(&store.tokens_path, marked).unwrap();
        assert!(store.reload_tokens());
        let unmarked = persisted("desktop", SystemTime::now(), false);
        write_persisted_unlocked(&store.tokens_path, &[unmarked]).unwrap();
        let blocker = store.tokens_path.with_extension("json.tmp");
        std::fs::create_dir(&blocker).unwrap();
        assert!(store.reload_tokens());
        std::fs::remove_dir(&blocker).unwrap();

        std::fs::write(&store.tokens_path, "[]").unwrap();
        assert!(store.reload_tokens());

        assert!(store.inner.lock().tokens.is_empty());
        assert!(load_tokens_from(&store.tokens_path).unwrap().is_empty());
    }

    #[test]
    fn a_client_label_survives_a_refresh_and_a_restart() {
        let store = test_store();
        let code = store.get_or_create_code();
        let label = Some("Mobile · Android 15".to_string());
        let token = store.try_pair(&code, test_ip(), label.clone()).unwrap();
        store.refresh_token(&token, false, None).unwrap();

        // What a restarted daemon loads.
        store.inner.lock().tokens = load_tokens_from(&store.tokens_path).unwrap();

        let inner = store.inner.lock();
        let names: Vec<_> = inner.tokens.iter().map(|t| t.name.clone()).collect();
        assert_eq!(names, [label.clone(), label]);
    }

    /// The clock stepped back between two refreshes.
    #[test]
    fn the_latest_label_survives_a_clock_step_back_and_a_restart() {
        let store = test_store();
        let now = SystemTime::now();
        for (name, age) in [("Mobile · Android 15", 60), ("Mobile · Android 16", 120)] {
            let token = PersistedToken {
                name: Some(name.to_string()),
                pairing_id: Some("phone".to_string()),
                ..persisted(name, now - Duration::from_secs(age), false)
            };
            append_persisted_token(&store.tokens_path, token).unwrap();
        }

        restart(&store);

        let listed = store.list_tokens();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name.as_deref(), Some("Mobile · Android 16"));
    }

    /// Tokens without a pairing id stay one entry each, whatever their label.
    #[test]
    fn older_entries_with_the_same_label_stay_separate() {
        let store = test_store();
        let token = pair_token(&store);
        store.inner.lock().tokens[0].pairing_id = None;
        let label = Some("Mobile · Android 16".to_string());

        store.refresh_token(&token, false, label.clone()).unwrap();
        store.refresh_token(&token, false, label.clone()).unwrap();

        let names: Vec<_> = store.list_tokens().into_iter().map(|t| t.name).collect();
        assert_eq!(names, [None, label.clone(), label]);
    }

    #[test]
    fn a_file_rewritten_by_an_older_cli_keeps_the_client_label() {
        let store = test_store();
        let code = store.get_or_create_code();
        let label = Some("Mobile · Android 15".to_string());
        store.try_pair(&code, test_ip(), label.clone()).unwrap();
        let mut tokens = load_persisted_unlocked(&store.tokens_path).unwrap();
        tokens[0].name = None;
        write_persisted_unlocked(&store.tokens_path, &tokens).unwrap();

        assert!(store.reload_tokens());

        assert_eq!(store.list_tokens()[0].name, label);
        let saved = load_persisted_unlocked(&store.tokens_path).unwrap();
        assert_eq!(saved[0].name, label);
    }

    fn restart(store: &AuthStore) {
        store.inner.lock().tokens = load_tokens_from(&store.tokens_path).unwrap();
    }

    fn set_age(store: &AuthStore, index: usize, age: Duration) {
        store.inner.lock().tokens[index].created_at = SystemTime::now() - age;
    }

    #[test]
    fn a_device_row_spans_its_valid_tokens() {
        let store = test_store();
        let first = pair_token(&store);
        store.refresh_token(&first, false, None).unwrap();
        store.refresh_token(&first, false, None).unwrap();
        for (index, days) in [(0, 10), (1, 6), (2, 1)] {
            set_age(&store, index, days * DAY);
        }
        let last_use = SystemTime::now() - 2 * DAY;
        for (index, at) in [(0, Some(last_use)), (1, None), (2, None)] {
            store.inner.lock().tokens[index].last_use.get_mut().at = at;
        }
        let created = |index: usize| unix_secs(store.inner.lock().tokens[index].created_at);

        let listed = store.list_tokens();

        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].created_at, created(0));
        assert_eq!(listed[0].expires_at, created(2) + TOKEN_TTL_SECS);
        assert_eq!(listed[0].last_used_at, Some(unix_secs(last_use)));

        // The pairing outlives its first token.
        let id = listed[0].id.clone();
        set_age(&store, 0, 15 * DAY);
        let listed = store.list_tokens();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].created_at, created(1));
    }

    #[test]
    fn removing_a_device_holds_after_a_restart() {
        let store = test_store();
        let phone = pair_token(&store);
        let refreshed = store.refresh_token(&phone, false, None).unwrap();
        let other = pair_token(&store);
        restart(&store);
        let id = store.list_tokens()[0].id.clone();

        assert_eq!(store.revoke_token(&id), Revocation::Revoked);
        restart(&store);

        assert!(!store.validate_token(&phone));
        assert!(!store.validate_token(&refreshed));
        assert!(store.validate_token(&other));
        assert_eq!(store.revoke_token(&id), Revocation::NotFound);
    }

    #[test]
    fn a_token_id_removes_its_whole_device() {
        let store = test_store();
        let phone = pair_token(&store);
        let refreshed = store.refresh_token(&phone, false, None).unwrap();
        let token_id = store.authenticate(&phone).unwrap().token_id;

        assert_eq!(store.revoke_token(&token_id), Revocation::Revoked);

        assert!(!store.validate_token(&refreshed));
        assert!(store.list_tokens().is_empty());
    }

    /// The memory and the file can evict different tokens.
    #[test]
    fn removing_a_device_drops_tokens_only_the_file_holds() {
        let store = test_store();
        let phone = pair_token(&store);
        let refreshed = store.refresh_token(&phone, false, None).unwrap();
        store.inner.lock().tokens.remove(0);
        let id = store.list_tokens()[0].id.clone();

        assert_eq!(store.revoke_token(&id), Revocation::Revoked);
        assert!(store.reload_tokens());

        assert!(!store.validate_token(&phone));
        assert!(!store.validate_token(&refreshed));
    }

    #[test]
    fn a_device_removal_the_file_missed_survives_a_reload() {
        let store = test_store();
        let phone = pair_token(&store);
        let refreshed = store.refresh_token(&phone, false, None).unwrap();
        let id = store.list_tokens()[0].id.clone();
        let blocker = store.tokens_path.with_extension("json.tmp");
        std::fs::create_dir(&blocker).unwrap();

        assert_eq!(store.revoke_token(&id), Revocation::NotSaved);
        assert!(store.reload_tokens());
        assert!(store.list_tokens().is_empty(), "still not writable");
        assert_eq!(store.revoke_token(&id), Revocation::NotSaved);

        std::fs::remove_dir(&blocker).unwrap();
        assert_eq!(store.revoke_token(&id), Revocation::Revoked, "a retry");
        assert!(store.reload_tokens());
        assert!(!store.validate_token(&phone));
        assert!(!store.validate_token(&refreshed));
        assert!(load_tokens_from(&store.tokens_path).unwrap().is_empty());
    }

    #[test]
    fn devices_paired_before_pairing_ids_stay_separate() {
        let store = test_store();
        let phone = pair_token(&store);
        store.inner.lock().tokens[0].pairing_id = None;

        let refreshed = store.refresh_token(&phone, false, None).unwrap();
        let listed = store.list_tokens();
        assert_eq!(listed.len(), 2);

        assert_eq!(store.revoke_token(&listed[0].id), Revocation::Revoked);
        assert!(!store.validate_token(&phone));
        assert!(store.validate_token(&refreshed));
    }

    #[test]
    fn a_file_rewritten_by_an_older_cli_keeps_the_pairing() {
        let store = test_store();
        let phone = pair_token(&store);
        store.refresh_token(&phone, false, None).unwrap();
        let id = store.list_tokens()[0].id.clone();
        let mut tokens = load_persisted_unlocked(&store.tokens_path).unwrap();
        for token in &mut tokens {
            token.pairing_id = None;
        }
        write_persisted_unlocked(&store.tokens_path, &tokens).unwrap();

        assert!(store.reload_tokens());
        restart(&store);

        let listed = store.list_tokens();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
    }

    /// What 0.49.0 reads and writes. It must keep every client signed in, and
    /// its rewrite must leave every token listed and removable.
    #[test]
    fn an_older_version_reads_the_file_and_its_rewrite_hides_no_token() {
        #[derive(Serialize, Deserialize)]
        struct TokenOf0490 {
            id: String,
            token_hmac: String,
            created_at: u64,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            last_used_at: Option<u64>,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            local_desktop: bool,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            name: Option<String>,
        }

        let store = test_store();
        let phone = pair_token(&store);
        let refreshed = store.refresh_token(&phone, false, None).unwrap();
        let file = std::fs::read_to_string(&store.tokens_path).unwrap();
        let old: Vec<TokenOf0490> = serde_json::from_str(&file).unwrap();
        assert_eq!(old.len(), 2);
        std::fs::write(&store.tokens_path, serde_json::to_string(&old).unwrap()).unwrap();

        restart(&store);

        assert!(store.validate_token(&phone));
        assert!(store.validate_token(&refreshed));
        let listed = store.list_tokens();
        assert_eq!(listed.len(), 2);
        assert!(
            listed
                .iter()
                .all(|device| store.revoke_token(&device.id) == Revocation::Revoked)
        );
        assert!(!store.validate_token(&phone));
        assert!(!store.validate_token(&refreshed));
    }

    #[test]
    fn one_device_refreshing_does_not_sign_another_out() {
        let store = test_store();
        let quiet = pair_token(&store);
        let busy = pair_token(&store);
        let mut newest = busy.clone();
        for _ in 0..MAX_TOKENS + 5 {
            newest = store.refresh_token(&newest, false, None).unwrap();
        }

        for _ in 0..2 {
            assert!(store.validate_token(&quiet));
            assert!(store.validate_token(&newest));
            assert!(!store.validate_token(&busy), "the busy device's oldest");
            assert_eq!(store.inner.lock().tokens.len(), MAX_TOKENS);
            assert_eq!(store.list_tokens().len(), 2);
            restart(&store);
        }
    }

    /// A daemon that runs for long can hold many expired records.
    #[test]
    fn expired_records_do_not_cost_a_device_its_old_token() {
        let store = test_store();
        let phone = pair_token(&store);
        let session = store.authenticate(&phone).unwrap();
        let expired = SystemTime::now() - 15 * DAY;
        let records: Vec<_> = (0..MAX_TOKENS - 1)
            .map(|index| persisted(&format!("expired-{index}"), expired, false))
            .map(|token| TokenRecord {
                id: token.id,
                token_hmac: token.token_hmac.into_bytes(),
                created_at: expired,
                last_use: Mutex::new(LastUse::default()),
                name: None,
                local_desktop: false,
                pairing_id: None,
                in_file: true,
            })
            .collect();
        store.inner.lock().tokens.splice(0..0, records);

        store.refresh_token(&phone, false, None).unwrap();

        assert!(store.session_is_live(&session));
        assert!(store.validate_token(&phone));
    }

    #[test]
    fn a_clock_step_back_does_not_drop_a_token() {
        let store = test_store();
        let phone = pair_token(&store);
        let created = store.inner.lock().tokens[0].created_at;
        store.inner.lock().tokens[0].created_at = SystemTime::now() + Duration::from_secs(60);

        let _ = pair_token(&store);

        // The clock caught up.
        store.inner.lock().tokens[0].created_at = created;
        assert!(store.validate_token(&phone));
    }
}
