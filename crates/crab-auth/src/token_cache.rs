//! Encrypted on-disk token storage.
//!
//! Tokens are stored as JSON files encrypted with ChaCha20-Poly1305 using a
//! machine-local key. Each provider gets its own file:
//! `{cache_dir}/{provider_name}.json.enc`.
//!
//! File-level locking prevents concurrent crab processes
//! from corrupting the cache during login/logout/refresh.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::error::{AuthError, Result};

/// Size of the ChaCha20-Poly1305 nonce in bytes.
const NONCE_SIZE: usize = 12;

/// Encrypted on-disk token storage.
///
/// Tokens are stored as JSON files encrypted with a machine-local key.
/// Each provider gets its own file: `{cache_dir}/{provider_name}.json.enc`.
///
/// File-level locking prevents concurrent crab
/// processes from corrupting the cache during login/logout/refresh.
pub struct TokenCache {
    cache_dir: PathBuf,
    /// Encryption key derived from machine identity.
    key: [u8; 32],
}

/// Cached token set for a single provider.
/// Debug output includes lifetime metadata only; serialization includes tokens.
#[derive(Clone, Serialize, Deserialize)]
pub struct CachedTokens {
    /// The OIDC ID token (JWT).
    pub id_token: String,
    /// OAuth2 access token used for managed service API authorization.
    #[serde(default)]
    pub access_token: Option<String>,
    /// The OIDC refresh token, if the IdP issued one.
    pub refresh_token: Option<String>,
    /// Identity claims extracted from the ID token.
    pub identity: TokenIdentity,
    /// Unix timestamp when the ID token was issued.
    pub issued_at: u64,
    /// Unix timestamp at which the access token expires, when known.
    #[serde(default)]
    pub expires_at: Option<u64>,
}

impl std::fmt::Debug for CachedTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedTokens")
            .field("issued_at", &self.issued_at)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Identity claims extracted from a JWT ID token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenIdentity {
    /// The `sub` (subject) claim — unique user identifier at the IdP.
    pub subject: String,
    /// The `email` claim, if present.
    pub email: Option<String>,
    /// The `name` claim, if present.
    pub name: Option<String>,
}

/// Expands the configured token-cache path.
#[must_use]
pub fn expand_token_cache_path(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(path)
}

impl TokenCache {
    #[cfg(all(test, feature = "crab-auth-client"))]
    pub(crate) fn test_cache(cache_dir: PathBuf) -> Self {
        Self {
            cache_dir,
            key: [46; 32],
        }
    }

    /// Create or open the token cache at the given directory.
    ///
    /// Creates the directory if it doesn't exist. Loads (or generates) the
    /// machine-local encryption key from macOS Keychain or a fallback file
    /// at `~/.config/crab/.token-key`.
    pub fn new(cache_dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&cache_dir)?;
        let key = load_or_create_key()?;
        Ok(Self { cache_dir, key })
    }

    /// Store tokens for the given provider. Encrypts and writes atomically
    /// via tempfile + rename.
    pub fn store(&self, provider: &str, id_token: &str, refresh_token: Option<&str>) -> Result<()> {
        self.store_tokens(provider, id_token, None, refresh_token, None)
    }

    /// Stores an OIDC token set including its service API access-token lifetime.
    pub fn store_oidc_tokens(
        &self,
        provider: &str,
        id_token: &str,
        access_token: &str,
        refresh_token: Option<&str>,
        expires_in_seconds: u64,
    ) -> Result<()> {
        let issued_at = unix_now();
        self.store_tokens(
            provider,
            id_token,
            Some(access_token),
            refresh_token,
            Some(issued_at.saturating_add(expires_in_seconds)),
        )
    }

    fn store_tokens(
        &self,
        provider: &str,
        id_token: &str,
        access_token: Option<&str>,
        refresh_token: Option<&str>,
        expires_at: Option<u64>,
    ) -> Result<()> {
        let identity = Self::parse_identity(id_token)?;
        let issued_at = unix_now();

        let cached = CachedTokens {
            id_token: id_token.to_owned(),
            access_token: access_token.map(str::to_owned),
            refresh_token: refresh_token.map(str::to_owned),
            identity,
            issued_at,
            expires_at,
        };
        self.persist_tokens(provider, &cached, None)
    }

    /// Atomically replaces the login used for a managed OIDC refresh.
    ///
    /// The returned tokens must belong to the original issuer and subject. A
    /// newer login or sign-out aborts publication of the refresh response.
    #[cfg(feature = "oidc-client")]
    pub fn store_refreshed_oidc_tokens(
        &self,
        provider: &str,
        issuer: &str,
        previous: &CachedTokens,
        tokens: &crate::OidcTokens,
    ) -> Result<()> {
        self.store_oidc_refresh(provider, issuer, previous, tokens, true)
    }

    #[cfg(feature = "crab-auth-client")]
    pub(crate) fn store_refreshed_id_token(
        &self,
        provider: &str,
        issuer: &str,
        previous: &CachedTokens,
        tokens: &crate::OidcTokens,
    ) -> Result<()> {
        self.store_oidc_refresh(provider, issuer, previous, tokens, false)
    }

    #[cfg(feature = "oidc-client")]
    fn store_oidc_refresh(
        &self,
        provider: &str,
        issuer: &str,
        previous: &CachedTokens,
        tokens: &crate::OidcTokens,
        include_access_token: bool,
    ) -> Result<()> {
        let identity = Self::oidc_identity(&tokens.id_token, issuer)?;
        if identity.subject != Self::oidc_identity(&previous.id_token, issuer)?.subject {
            return Err(AuthError::CredentialsExpired(
                "OIDC refresh changed the login identity".into(),
            ));
        }
        let issued_at = unix_now();
        let cached = CachedTokens {
            id_token: tokens.id_token.clone(),
            access_token: include_access_token.then(|| tokens.access_token.clone()),
            refresh_token: tokens
                .refresh_token
                .clone()
                .or_else(|| previous.refresh_token.clone()),
            identity,
            issued_at,
            expires_at: include_access_token.then(|| issued_at.saturating_add(tokens.expires_in)),
        };
        self.persist_tokens(provider, &cached, Some(previous))
    }

    fn persist_tokens(
        &self,
        provider: &str,
        cached: &CachedTokens,
        previous: Option<&CachedTokens>,
    ) -> Result<()> {
        let tmp = self.prepare(cached)?;
        let path = self.token_path(provider);
        // Serialize the comparison and replacement with login and sign-out.
        let _lock = lock_dir(&self.cache_dir)?;
        if let Some(previous) = previous
            && !self
                .load_locked::<CachedTokens>(&path)?
                .is_some_and(|current| {
                    current.id_token == previous.id_token
                        && current.access_token == previous.access_token
                        && current.refresh_token == previous.refresh_token
                        && current.issued_at == previous.issued_at
                        && current.expires_at == previous.expires_at
                })
        {
            return Err(AuthError::CredentialsExpired(
                "cached OIDC login changed during refresh".into(),
            ));
        }
        tmp.persist(&path).map_err(|e| AuthError::Io(e.error))?;
        Ok(())
    }

    /// Load tokens for the given provider. Returns `None` if not cached.
    ///
    /// Decrypts and deserializes the token file. Returns `None` if the file
    /// does not exist. Lock, read, decryption, and parse failures remain errors.
    pub fn load(&self, provider: &str) -> Result<Option<CachedTokens>> {
        let path = self.token_path(provider);
        let _lock = lock_dir(&self.cache_dir)?;
        self.load_locked(&path)
    }

    fn prepare(&self, cached: &impl Serialize) -> Result<tempfile::NamedTempFile> {
        let plaintext =
            serde_json::to_vec(cached).map_err(|source| AuthError::SerializeTokens { source })?;

        let ciphertext = self.encrypt(&plaintext)?;

        // Atomic write: tempfile in the same directory, then rename.
        let mut tmp = tempfile::NamedTempFile::new_in(&self.cache_dir)?;
        tmp.write_all(&ciphertext)?;
        tmp.as_file().sync_all()?;

        Ok(tmp)
    }

    fn load_locked<T: serde::de::DeserializeOwned>(&self, path: &Path) -> Result<Option<T>> {
        // Classify absence while holding the same lock as logout. An earlier
        // existence probe can race deletion and also conceal filesystem errors.
        let ciphertext = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let plaintext = self.decrypt(&ciphertext)?;

        let cached: T = serde_json::from_slice(&plaintext)
            .map_err(|source| AuthError::ParseCachedTokens { source })?;
        Ok(Some(cached))
    }

    /// Load tokens from the first existing provider key in `providers`.
    ///
    /// This is useful for callers that intentionally support multiple
    /// provider-specific cache names.
    pub fn load_any(&self, providers: &[&str]) -> Result<Option<CachedTokens>> {
        for provider in providers {
            if let Some(tokens) = self.load(provider)? {
                return Ok(Some(tokens));
            }
        }
        Ok(None)
    }

    /// Delete tokens for the given provider.
    pub fn delete(&self, provider: &str) -> Result<()> {
        let path = self.token_path(provider);
        let _lock = lock_dir(&self.cache_dir)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Delete tokens for all given provider keys.
    pub fn delete_all_names(&self, providers: &[&str]) -> Result<()> {
        for provider in providers {
            self.delete(provider)?;
        }
        Ok(())
    }

    /// Delete tokens for all providers.
    pub fn delete_all(&self) -> Result<()> {
        let _lock = lock_dir(&self.cache_dir)?;
        let entries = match fs::read_dir(&self.cache_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };

        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_string_lossy().ends_with(".json.enc") {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Extract identity claims from a JWT ID token.
    ///
    /// Splits the JWT on `.`, base64-decodes the second part (payload), and
    /// extracts `sub`, `email`, `name` fields. No signature verification —
    /// the IdP already validated it.
    pub fn parse_identity(id_token: &str) -> Result<TokenIdentity> {
        let claims = Self::decode_id_token_claims(id_token)?;
        Self::identity_from_claims(&claims)
    }

    /// Reads the subject of an issuer-bound ID token obtained during OIDC login.
    ///
    /// The parsed claims identify the cached session. The API still verifies
    /// the access token before accepting any request.
    #[cfg(feature = "oidc-client")]
    pub fn oidc_identity(id_token: &str, issuer: &str) -> Result<TokenIdentity> {
        let claims = Self::decode_id_token_claims(id_token)?;
        if claims.get("iss").and_then(serde_json::Value::as_str) != Some(issuer) {
            return Err(AuthError::CredentialsExpired(
                "cached ID token issuer changed".into(),
            ));
        }
        let identity = Self::identity_from_claims(&claims)?;
        if identity.subject.is_empty() {
            return Err(AuthError::InvalidJwt("empty OIDC subject claim".into()));
        }
        Ok(identity)
    }

    fn decode_id_token_claims(id_token: &str) -> Result<serde_json::Value> {
        let parts: Vec<&str> = id_token.splitn(3, '.').collect();
        if parts.len() < 2 {
            return Err(AuthError::InvalidJwt(
                "expected at least header.payload".into(),
            ));
        }

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(parts[1])
            .map_err(|source| AuthError::JwtPayloadBase64 { source })?;

        serde_json::from_slice(&payload_bytes)
            .map_err(|source| AuthError::JwtPayloadJson { source })
    }

    fn identity_from_claims(claims: &serde_json::Value) -> Result<TokenIdentity> {
        let subject = claims
            .get("sub")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AuthError::InvalidJwt("missing required 'sub' claim".into()))?
            .to_owned();

        let email = claims
            .get("email")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let name = claims
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_owned);

        Ok(TokenIdentity {
            subject,
            email,
            name,
        })
    }

    /// Path to the encrypted token file for a provider.
    fn token_path(&self, provider: &str) -> PathBuf {
        self.cache_dir.join(format!("{provider}.json.enc"))
    }

    /// Encrypt plaintext with ChaCha20-Poly1305. Prepends a random 12-byte nonce.
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let key = Key::from_slice(&self.key);
        let cipher = ChaCha20Poly1305::new(key);

        let mut nonce_bytes = [0u8; NONCE_SIZE];
        rand::rng().fill(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let ciphertext = cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| AuthError::Crypto {
                operation: "encryption",
                reason: e.to_string(),
            })?;

        let mut out = Vec::with_capacity(NONCE_SIZE + ciphertext.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Decrypt ciphertext. Expects the 12-byte nonce prepended to the data.
    fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        if data.len() < NONCE_SIZE {
            return Err(AuthError::Crypto {
                operation: "decryption",
                reason: "encrypted token file too short".into(),
            });
        }

        let (nonce_bytes, ciphertext) = data.split_at(NONCE_SIZE);
        let key = Key::from_slice(&self.key);
        let cipher = ChaCha20Poly1305::new(key);
        let nonce = Nonce::from_slice(nonce_bytes);

        cipher
            .decrypt(nonce, ciphertext)
            .map_err(|e| AuthError::Crypto {
                operation: "decryption",
                reason: e.to_string(),
            })
    }
}

/// A verified server identity and its opaque credential. Never log or render this record.
#[derive(Clone, Serialize, Deserialize)]
pub struct ServerLogin {
    pub login: String,
    pub node_id: String,
    pub token: String,
    pub generation: uuid::Uuid,
}

// Flattening keeps the original accounts-v1 identity readable. Rotation replaces
// a credential by stable viewer ID and never archives an older token for that ID.
#[derive(Serialize, Deserialize)]
struct HostAccounts {
    #[serde(flatten)]
    active: ServerLogin,
    #[serde(default)]
    saved: Vec<ServerLogin>,
}

/// Active logins indexed by canonical HTTPS authority, isolated from provider logout.
pub struct ServerLogins(TokenCache);

impl ServerLogins {
    /// Open private storage outside the project's configurable token cache.
    pub fn open() -> Result<Self> {
        let dir = dirs_key_dir()?.join("server");
        if !dir.is_absolute() {
            return Err(AuthError::KeyStore(
                "server credentials require an absolute home directory".into(),
            ));
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&dir)?;
        let metadata = dir.symlink_metadata()?;
        if !metadata.is_dir() {
            return Err(AuthError::KeyStore(
                "invalid server credential directory".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid takes no arguments and has no preconditions.
            let user = unsafe { libc::geteuid() };
            if metadata.uid() != user || metadata.mode() & 0o077 != 0 {
                return Err(AuthError::KeyStore(
                    "server credential directory must be private".into(),
                ));
            }
        }
        Ok(Self(TokenCache::new(dir)?))
    }

    // Provider logout sweeps *.json.enc even if a project points its provider
    // cache at this directory. Use a separate suffix for the hosted account map.
    const FILE: &'static str = "accounts-v1.enc";

    fn read_locked(&self) -> Result<BTreeMap<String, HostAccounts>> {
        Ok(self
            .0
            .load_locked(&self.0.cache_dir.join(Self::FILE))?
            .unwrap_or_default())
    }

    /// Read active accounts without holding the lock during network requests.
    pub fn snapshot(&self) -> Result<BTreeMap<String, ServerLogin>> {
        let _lock = read_lock_dir(&self.0.cache_dir)?;
        Ok(self
            .read_locked()?
            .into_iter()
            .map(|(host, accounts)| (host, accounts.active))
            .collect())
    }

    /// Read one saved credential and the active generation to compare after verification.
    pub fn candidate(&self, host: &str, user: &str) -> Result<Option<(uuid::Uuid, ServerLogin)>> {
        let _lock = read_lock_dir(&self.0.cache_dir)?;
        let Some(accounts) = self.read_locked()?.remove(host) else {
            return Ok(None);
        };
        let generation = accounts.active.generation;
        Ok(std::iter::once(accounts.active)
            .chain(accounts.saved)
            .find(|a| a.login.eq_ignore_ascii_case(user))
            .map(|a| (generation, a)))
    }

    /// Replace or remove only the login inspected before validation.
    pub fn replace(
        &self,
        host: &str,
        expected: Option<uuid::Uuid>,
        login: Option<ServerLogin>,
    ) -> Result<()> {
        let _lock = lock_dir(&self.0.cache_dir)?;
        let path = self.0.cache_dir.join(Self::FILE);
        let mut accounts = self.read_locked()?;
        let prior = accounts.remove(host);
        if prior.as_ref().map(|entry| entry.active.generation) != expected {
            return Err(AuthError::CredentialsExpired(
                "server account changed during operation".into(),
            ));
        }
        if let Some(login) = login {
            let saved = prior
                .into_iter()
                .flat_map(|a| std::iter::once(a.active).chain(a.saved))
                .filter(|a| {
                    a.node_id != login.node_id && !a.login.eq_ignore_ascii_case(&login.login)
                })
                .collect();
            accounts.insert(
                host.to_owned(),
                HostAccounts {
                    active: login,
                    saved,
                },
            );
        }
        self.0
            .prepare(&accounts)?
            .persist(path)
            .map_err(|e| AuthError::Io(e.error))?;
        Ok(())
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Machine-local encryption key management
// ---------------------------------------------------------------------------

/// Load or create the machine-local encryption key.
///
/// On macOS, tries the Keychain via the `security` CLI first. If that fails
/// (or on other platforms), falls back to a file at
/// `~/.config/crab/.token-key` with `0600` permissions.
///
/// Set `CRAB_NO_KEYCHAIN=1` to skip Keychain entirely (useful for testing,
/// SSH sessions, or environments where the Keychain triggers GUI dialogs).
fn load_or_create_key() -> Result<[u8; 32]> {
    #[cfg(target_os = "macos")]
    {
        let skip_keychain = std::env::var("CRAB_NO_KEYCHAIN")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        if !skip_keychain {
            match keychain_load_key() {
                Ok(key) => return Ok(key),
                Err(e) => {
                    tracing::debug!(
                        error = %e,
                        "macOS Keychain unavailable, falling back to file-based key"
                    );
                }
            }
        } else {
            tracing::debug!("CRAB_NO_KEYCHAIN set, using file-based key");
        }
    }

    file_based_key()
}

/// Try to load the encryption key from macOS Keychain via the `security` CLI.
///
/// First checks that a usable keychain exists (via `security list-keychains`)
/// to avoid triggering a macOS GUI dialog when no keychain is available
/// (e.g., in SSH sessions, CI, or sandboxed environments).
#[cfg(target_os = "macos")]
fn keychain_load_key() -> Result<[u8; 32]> {
    use std::process::{Command, Stdio};

    keychain_load_key_with(|args| {
        Command::new("security")
            .args(args)
            .stderr(Stdio::null())
            .output()
    })
}

#[cfg(target_os = "macos")]
fn keychain_load_key_with(
    mut run: impl FnMut(&[&str]) -> std::io::Result<std::process::Output>,
) -> Result<[u8; 32]> {
    let list_output = run(&["list-keychains", "-d", "user"])?;
    if !list_output.status.success() {
        return Err(AuthError::KeyStore(
            "security list-keychains failed — no usable keychain".into(),
        ));
    }
    let keychains = String::from_utf8_lossy(&list_output.stdout);
    if keychains.trim().is_empty() || !keychains.contains("login.keychain") {
        return Err(AuthError::KeyStore(
            "no login keychain found — skipping Keychain storage".into(),
        ));
    }

    let service = "crab-token-cache";
    let account = "encryption-key";
    let lookup = ["find-generic-password", "-s", service, "-a", account, "-w"];
    let output = run(&lookup)?;
    if output.status.success() {
        return hex_to_key(String::from_utf8_lossy(&output.stdout).trim());
    }

    let mut key = [0u8; 32];
    rand::rng().fill(&mut key);
    let hex = key.iter().map(|b| format!("{b:02x}")).collect::<String>();
    // A failed lookup does not prove absence. Create without updating: replacing
    // an existing key would make every token encrypted with it unreadable.
    let output = run(&[
        "add-generic-password",
        "-s",
        service,
        "-a",
        account,
        "-w",
        &hex,
    ])?;
    if output.status.success() {
        return Ok(key);
    }

    // Another creator may have won. Only the stored key is authoritative;
    // never return the unused candidate when creation fails.
    let winner = run(&lookup)?;
    if winner.status.success() {
        return hex_to_key(String::from_utf8_lossy(&winner.stdout).trim());
    }
    Err(AuthError::KeyStore(
        "failed to create or read encryption key in macOS Keychain".into(),
    ))
}

/// Decode a 64-char hex string into a 32-byte key.
#[cfg(target_os = "macos")]
fn hex_to_key(hex: &str) -> Result<[u8; 32]> {
    if hex.len() != 64 {
        return Err(AuthError::KeyStore(format!(
            "keychain key has unexpected length {} (expected 64 hex chars)",
            hex.len()
        )));
    }
    if !hex.is_ascii() {
        return Err(AuthError::KeyStore(
            "keychain key contains non-ASCII hex characters".to_owned(),
        ));
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|e| AuthError::KeyStore(format!("keychain key contains invalid hex: {e}")))?;
    }
    Ok(key)
}

/// Load or create the encryption key from `~/.config/crab/.token-key`.
fn file_based_key() -> Result<[u8; 32]> {
    let key_dir = dirs_key_dir()?;
    fs::create_dir_all(&key_dir)?;
    let key_path = key_dir.join(".token-key");
    {
        let _lock = read_lock_dir(&key_dir)?;
        if key_path.try_exists()? {
            return read_key_file(&key_path);
        }
    }
    // A competing initializer can publish between locks. Its key wins.
    let _lock = lock_dir(&key_dir)?;
    if key_path.try_exists()? {
        return read_key_file(&key_path);
    }

    // Generate a new random key.
    let mut key = [0u8; 32];
    rand::rng().fill(&mut key);

    // Write with restrictive permissions.
    match write_key_file(&key_path, &key) {
        Ok(()) => Ok(key),
        Err(AuthError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // Another Crab process won the create-new race. Use its key so
            // concurrent provider construction remains deterministic.
            read_key_file(&key_path)
        }
        Err(error) => Err(error),
    }
}

fn read_key_file(path: &Path) -> Result<[u8; 32]> {
    let data = fs::read(path)?;
    if data.len() != 32 {
        return Err(AuthError::KeyStore(format!(
            "token key file has unexpected size {} (expected 32 bytes)",
            data.len()
        )));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&data);
    Ok(key)
}

/// Publish a complete key without replacing an existing key file.
fn write_key_file(path: &Path, key: &[u8; 32]) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "key path has no parent")
    })?;
    // tempfile creates Unix files with mode 0600. Prepare and sync all bytes
    // before exposing the final name, so a failed write cannot leave a short key.
    let mut prepared = tempfile::NamedTempFile::new_in(parent)?;
    prepared.write_all(key)?;
    prepared.as_file().sync_all()?;
    prepared
        .persist_noclobber(path)
        .map_err(|error| AuthError::Io(error.error))?;
    Ok(())
}

/// Resolve `~/.config/crab/` for the key file location.
fn dirs_key_dir() -> Result<PathBuf> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map_err(|_| AuthError::KeyStore("cannot determine home directory for token key".into()))?;
    Ok(PathBuf::from(home).join(".config").join("crab"))
}

// ---------------------------------------------------------------------------
// File-level locking
// ---------------------------------------------------------------------------

fn directory_lock_file(dir: &Path) -> Result<fs::File> {
    Ok(fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".lock"))?)
}

// Concurrent HTTPS helpers can read together. Replacement and logout still
// need the exclusive lock on this same file.
fn read_lock_dir(dir: &Path) -> Result<fs::File> {
    let file = directory_lock_file(dir)?;
    file.lock_shared()?;
    Ok(file)
}

fn lock_dir(dir: &Path) -> Result<fs::File> {
    let file = directory_lock_file(dir)?;
    file.lock()?;
    Ok(file)
}

#[cfg(test)]
#[path = "token_cache_tests.rs"]
mod tests;
