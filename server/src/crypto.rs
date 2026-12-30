use std::path::{Path, PathBuf};
use std::sync::Mutex;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use anyhow::Context;
use argon2::Argon2;
use hkdf::Hkdf;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// Encrypted text prefix: `ENC:1:<base64(nonce||ciphertext||tag)>`
const ENC_TEXT_PREFIX: &str = "ENC:1:";
/// Encrypted blob magic header (4 bytes)
const ENC_BLOB_MAGIC: &[u8; 4] = b"ENCB";

// Argon2id parameters
const ARGON2_M_COST: u32 = 65_536; // 64 MiB
const ARGON2_T_COST: u32 = 3;
const ARGON2_P_COST: u32 = 4;
const ARGON2_OUTPUT_LEN: usize = 32;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12; // AES-256-GCM nonce
const DEK_LEN: usize = 32;
const TAG_LEN: usize = 16; // AES-GCM authentication tag

/// On-disk auth configuration stored as `{data_dir}/auth.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthConfig {
    pub version: u32,
    /// Base64-encoded 16-byte Argon2 salt.
    pub argon2_salt: String,
    /// Base64-encoded 32-byte auth verification key.
    pub auth_key: String,
    /// Base64-encoded (nonce[12] || ciphertext || tag[16]) of the DEK.
    pub encrypted_dek: String,
    /// Base64-encoded 12-byte nonce used to encrypt the DEK.
    pub dek_nonce: String,
}

/// In-memory crypto state, behind a Mutex in AppState.
pub struct CryptoState {
    data_dir: PathBuf,
    auth_config: Option<AuthConfig>,
    /// Cached DEK after successful unlock.
    dek: Option<[u8; DEK_LEN]>,
    /// SHA-256 of the verified password for fast subsequent checks.
    password_hash_cache: Option<[u8; 32]>,
    /// Bumped whenever the auth config or lock state changes, so a derivation
    /// that started before a concurrent change cannot install stale state.
    generation: u64,
}

/// What a password check needs to do, decided under a short lock.
pub enum VerifyPlan {
    Uninitialized,
    /// The unlocked password cache matched; the DEK can be used immediately.
    Verified {
        dek: [u8; DEK_LEN],
    },
    /// A full Argon2id derivation is needed outside the state lock.
    Derive {
        config: AuthConfig,
        generation: u64,
    },
}

impl CryptoState {
    /// Load auth config from disk. Does NOT unlock (no DEK in memory yet).
    pub fn load(data_dir: &Path) -> anyhow::Result<Self> {
        let auth_path = data_dir.join("auth.json");
        let auth_config = if auth_path.exists() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&auth_path, std::fs::Permissions::from_mode(0o600))?;
            }
            let json = std::fs::read_to_string(&auth_path).with_context(|| {
                format!("Failed to read auth config at {}", auth_path.display())
            })?;
            Some(serde_json::from_str::<AuthConfig>(&json).with_context(|| {
                format!(
                    "Invalid auth config JSON at {}. Refusing to start to avoid data-loss during re-setup.",
                    auth_path.display()
                )
            })?)
        } else {
            None
        };

        Ok(CryptoState {
            data_dir: data_dir.to_path_buf(),
            auth_config,
            dek: None,
            password_hash_cache: None,
            generation: 0,
        })
    }

    pub fn is_initialized(&self) -> bool {
        self.auth_config.is_some()
    }

    pub fn is_unlocked(&self) -> bool {
        self.dek.is_some()
    }

    /// Get a copy of the DEK if unlocked.
    pub fn get_dek(&self) -> Option<[u8; DEK_LEN]> {
        self.dek
    }

    /// Install material already derived outside the lock.
    pub fn install_setup(
        &mut self,
        password: &str,
        config: AuthConfig,
        dek: [u8; DEK_LEN],
    ) -> anyhow::Result<()> {
        if self.auth_config.is_some() {
            anyhow::bail!("Password already configured");
        }
        let auth_path = self.data_dir.join("auth.json");
        let json = serde_json::to_string_pretty(&config)?;
        atomic_write(&auth_path, json.as_bytes())?;

        self.auth_config = Some(config);
        self.dek = Some(dek);
        self.password_hash_cache = Some(sha256_hash(password.as_bytes()));
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    /// Snapshot of the auth configuration for a password change or verify.
    pub fn auth_config_snapshot(&self) -> Option<AuthConfig> {
        self.auth_config.clone()
    }

    /// Decide whether a password can be checked from the unlocked cache or
    /// needs a derivation outside the lock. Never runs Argon2 here.
    pub fn plan_verify(&self, password: &str) -> VerifyPlan {
        let Some(config) = &self.auth_config else {
            return VerifyPlan::Uninitialized;
        };

        if let (Some(cached_hash), Some(dek)) = (&self.password_hash_cache, &self.dek) {
            let incoming_hash = sha256_hash(password.as_bytes());
            if constant_time_eq(&incoming_hash, cached_hash) {
                return VerifyPlan::Verified { dek: *dek };
            }
            // On a mismatch deliberately fall through to the slow path so
            // wrong-password attempts always pay the full Argon2id cost;
            // returning early would let attackers brute-force at SHA-256 speed
            // whenever the server is unlocked (i.e. almost always).
        }

        VerifyPlan::Derive {
            config: config.clone(),
            generation: self.generation,
        }
    }

    /// Record a successful derivation unless the auth config changed while
    /// the thread was working. A concurrent lock does not invalidate this
    /// request's key snapshot, but prevents repopulating the unlocked cache.
    pub fn finish_derived_verify(
        &mut self,
        config: &AuthConfig,
        generation: u64,
        password: &str,
        dek: [u8; DEK_LEN],
    ) -> bool {
        if self.auth_config.as_ref() != Some(config) {
            return false;
        }
        if self.generation == generation {
            self.dek = Some(dek);
            self.password_hash_cache = Some(sha256_hash(password.as_bytes()));
        }
        true
    }

    /// Install a new password config that wraps the existing DEK.
    pub fn install_changed_password(
        &mut self,
        password: &str,
        config: AuthConfig,
        dek: [u8; DEK_LEN],
    ) -> anyhow::Result<()> {
        if self.auth_config.is_none() {
            anyhow::bail!("No password configured");
        }
        let auth_path = self.data_dir.join("auth.json");
        let json = serde_json::to_string_pretty(&config)?;
        atomic_write(&auth_path, json.as_bytes())?;

        self.auth_config = Some(config);
        self.dek = Some(dek);
        self.password_hash_cache = Some(sha256_hash(password.as_bytes()));
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    /// Clear DEK and session cache (lock the server).
    pub fn lock(&mut self) {
        self.dek = None;
        self.password_hash_cache = None;
        self.generation = self.generation.wrapping_add(1);
    }
}

/// Derive a fresh random DEK, wrap it with a new password, and return both.
pub fn create_auth_material(password: &str) -> anyhow::Result<(AuthConfig, [u8; DEK_LEN])> {
    let mut salt = [0u8; SALT_LEN];
    rand::rng().fill_bytes(&mut salt);
    let master_key = derive_master_key(password, &salt)?;
    let auth_key = hkdf_derive(&master_key, b"copywraith-auth")?;
    let kek = hkdf_derive(&master_key, b"copywraith-kek")?;

    let mut dek = [0u8; DEK_LEN];
    rand::rng().fill_bytes(&mut dek);

    let config = build_auth_config(&salt, &auth_key, &kek, &dek)?;
    Ok((config, dek))
}

/// Wrap an existing DEK with a new password and fresh salt/nonce.
pub fn rewrap_auth_config(dek: &[u8; DEK_LEN], password: &str) -> anyhow::Result<AuthConfig> {
    let mut salt = [0u8; SALT_LEN];
    rand::rng().fill_bytes(&mut salt);
    let master_key = derive_master_key(password, &salt)?;
    let auth_key = hkdf_derive(&master_key, b"copywraith-auth")?;
    let kek = hkdf_derive(&master_key, b"copywraith-kek")?;
    build_auth_config(&salt, &auth_key, &kek, dek)
}

fn build_auth_config(
    salt: &[u8; SALT_LEN],
    auth_key: &[u8; 32],
    kek: &[u8; 32],
    dek: &[u8; DEK_LEN],
) -> anyhow::Result<AuthConfig> {
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(kek)
        .map_err(|e| anyhow::anyhow!("Failed to create cipher: {}", e))?;
    let nonce = Nonce::from(nonce_bytes);
    let encrypted_dek = cipher
        .encrypt(&nonce, dek.as_ref())
        .map_err(|e| anyhow::anyhow!("Failed to encrypt DEK: {}", e))?;

    Ok(AuthConfig {
        version: 1,
        argon2_salt: base64_encode(salt),
        auth_key: base64_encode(auth_key),
        encrypted_dek: base64_encode(&encrypted_dek),
        dek_nonce: base64_encode(&nonce_bytes),
    })
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct VerifyPasswordStats {
    pub calls: usize,
    pub active: usize,
    pub max_active: usize,
}

#[cfg(test)]
pub(crate) static VERIFY_PASSWORD_TRACE: std::sync::Mutex<Vec<(String, VerifyPasswordStats)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) struct VerifyPasswordGuard(String);

#[cfg(test)]
impl Drop for VerifyPasswordGuard {
    fn drop(&mut self) {
        let mut trace = VERIFY_PASSWORD_TRACE.lock().unwrap();
        if let Some((_, stats)) = trace.iter_mut().find(|(name, _)| name == &self.0) {
            stats.active = stats.active.saturating_sub(1);
        }
    }
}

#[cfg(test)]
fn trace_verify_start(password: &str) -> VerifyPasswordGuard {
    let mut trace = VERIFY_PASSWORD_TRACE.lock().unwrap();
    let stats = match trace.iter_mut().find(|(name, _)| name == password) {
        Some((_, stats)) => stats,
        None => {
            trace.push((password.to_string(), VerifyPasswordStats::default()));
            &mut trace.last_mut().unwrap().1
        }
    };
    stats.calls += 1;
    stats.active += 1;
    stats.max_active = stats.max_active.max(stats.active);
    VerifyPasswordGuard(password.to_string())
}

#[cfg(test)]
pub(crate) fn verify_password_stats(password: &str) -> VerifyPasswordStats {
    let trace = VERIFY_PASSWORD_TRACE.lock().unwrap();
    trace
        .iter()
        .find(|(name, _)| name == password)
        .map(|(_, stats)| VerifyPasswordStats {
            calls: stats.calls,
            active: stats.active,
            max_active: stats.max_active,
        })
        .unwrap_or_default()
}

/// Run the full password derivation and return the DEK on success, or `None`
/// when the password does not match. Intended to run on a blocking worker.
pub fn verify_password(
    config: &AuthConfig,
    password: &str,
) -> anyhow::Result<Option<[u8; DEK_LEN]>> {
    #[cfg(test)]
    let _verify_guard = trace_verify_start(password);
    let salt = base64_decode(&config.argon2_salt)?;
    let stored_auth_key = base64_decode(&config.auth_key)?;
    let master_key = derive_master_key(password, &salt)?;
    let auth_key = hkdf_derive(&master_key, b"copywraith-auth")?;
    if !constant_time_eq(&auth_key, &stored_auth_key) {
        return Ok(None);
    }

    let kek = hkdf_derive(&master_key, b"copywraith-kek")?;
    let encrypted_dek = base64_decode(&config.encrypted_dek)?;
    let nonce_bytes = base64_decode(&config.dek_nonce)?;
    let cipher = Aes256Gcm::new_from_slice(&kek)
        .map_err(|e| anyhow::anyhow!("Failed to create cipher: {}", e))?;
    let nonce = Nonce::try_from(nonce_bytes.as_slice())
        .map_err(|_| anyhow::anyhow!("Invalid DEK nonce length"))?;
    let dek_bytes = cipher
        .decrypt(&nonce, encrypted_dek.as_ref())
        .map_err(|e| anyhow::anyhow!("Failed to decrypt DEK: {}", e))?;

    let mut dek = [0u8; DEK_LEN];
    if dek_bytes.len() != DEK_LEN {
        anyhow::bail!("Decrypted DEK has wrong length: {}", dek_bytes.len());
    }
    dek.copy_from_slice(&dek_bytes);
    Ok(Some(dek))
}

// ---------------------------------------------------------------------------
// Standalone encryption functions (used by storage layer)
// ---------------------------------------------------------------------------

/// Encrypt text content. Returns `ENC:1:<base64(nonce||ciphertext||tag)>`.
pub fn encrypt_text(dek: &[u8; DEK_LEN], plaintext: &str) -> anyhow::Result<String> {
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce_bytes);

    let cipher = Aes256Gcm::new_from_slice(dek)
        .map_err(|e| anyhow::anyhow!("Failed to create cipher: {}", e))?;
    let nonce = Nonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext.as_bytes())
        .map_err(|e| anyhow::anyhow!("Encryption failed: {}", e))?;

    // nonce || ciphertext (includes tag)
    let mut combined = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ciphertext);

    Ok(format!("{}{}", ENC_TEXT_PREFIX, base64_encode(&combined)))
}

/// Decrypt text content. Handles both encrypted (`ENC:1:...`) and plaintext.
pub fn decrypt_text(dek: &[u8; DEK_LEN], stored: &str) -> anyhow::Result<String> {
    let payload = match stored.strip_prefix(ENC_TEXT_PREFIX) {
        Some(b64) => b64,
        None => return Ok(stored.to_string()), // plaintext passthrough
    };

    let combined = base64_decode(payload)?;
    if combined.len() < NONCE_LEN + TAG_LEN {
        anyhow::bail!("Encrypted text too short");
    }

    let (nonce_bytes, ciphertext) = combined.split_at(NONCE_LEN);
    let cipher = Aes256Gcm::new_from_slice(dek)
        .map_err(|e| anyhow::anyhow!("Failed to create cipher: {}", e))?;
    let nonce = Nonce::try_from(nonce_bytes)
        .map_err(|_| anyhow::anyhow!("Invalid ciphertext nonce length"))?;
    let plaintext = cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|e| anyhow::anyhow!("Decryption failed: {}", e))?;

    String::from_utf8(plaintext).map_err(|e| anyhow::anyhow!("Invalid UTF-8 after decrypt: {}", e))
}

/// Encrypt blob data. Returns `ENCB || nonce[12] || ciphertext || tag[16]`.
pub fn encrypt_blob(dek: &[u8; DEK_LEN], data: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce_bytes);

    let cipher = Aes256Gcm::new_from_slice(dek)
        .map_err(|e| anyhow::anyhow!("Failed to create cipher: {}", e))?;
    let nonce = Nonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(&nonce, data)
        .map_err(|e| anyhow::anyhow!("Blob encryption failed: {}", e))?;

    let mut out = Vec::with_capacity(4 + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(ENC_BLOB_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypt blob data. Handles both encrypted (ENCB header) and raw blobs.
pub fn decrypt_blob(dek: &[u8; DEK_LEN], data: &[u8]) -> anyhow::Result<Vec<u8>> {
    if data.len() < 4 || &data[..4] != ENC_BLOB_MAGIC {
        return Ok(data.to_vec()); // raw passthrough
    }

    let rest = &data[4..];
    if rest.len() < NONCE_LEN + TAG_LEN {
        anyhow::bail!("Encrypted blob too short");
    }

    let (nonce_bytes, ciphertext) = rest.split_at(NONCE_LEN);
    let cipher = Aes256Gcm::new_from_slice(dek)
        .map_err(|e| anyhow::anyhow!("Failed to create cipher: {}", e))?;
    let nonce = Nonce::try_from(nonce_bytes)
        .map_err(|_| anyhow::anyhow!("Invalid ciphertext nonce length"))?;
    let plaintext = cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|e| anyhow::anyhow!("Blob decryption failed: {}", e))?;

    Ok(plaintext)
}

/// Returns true if the stored value has the form `encrypt_text` gives it. The
/// prefix alone is not enough: people also copy text that starts with it.
pub fn is_encrypted_text(stored: &str) -> bool {
    stored
        .strip_prefix(ENC_TEXT_PREFIX)
        .and_then(|payload| base64_decode(payload).ok())
        .is_some_and(|combined| combined.len() >= NONCE_LEN + TAG_LEN)
}

/// Returns true if the stored blob has the ENCB header.
pub fn is_encrypted_blob(data: &[u8]) -> bool {
    data.len() >= 4 && &data[..4] == ENC_BLOB_MAGIC
}

/// Thread-safe wrapper for use in AppState.
pub type SharedCryptoState = Mutex<CryptoState>;

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn derive_master_key(password: &str, salt: &[u8]) -> anyhow::Result<[u8; ARGON2_OUTPUT_LEN]> {
    let params = argon2::Params::new(
        ARGON2_M_COST,
        ARGON2_T_COST,
        ARGON2_P_COST,
        Some(ARGON2_OUTPUT_LEN),
    )
    .map_err(|e| anyhow::anyhow!("Invalid Argon2 params: {}", e))?;
    let argon2 = Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);

    let mut output = [0u8; ARGON2_OUTPUT_LEN];
    argon2
        .hash_password_into(password.as_bytes(), salt, &mut output)
        .map_err(|e| anyhow::anyhow!("Argon2 hash failed: {}", e))?;

    Ok(output)
}

fn hkdf_derive(ikm: &[u8], info: &[u8]) -> anyhow::Result<[u8; 32]> {
    let hk = Hkdf::<Sha256>::new(None, ikm);
    let mut output = [0u8; 32];
    hk.expand(info, &mut output)
        .map_err(|e| anyhow::anyhow!("HKDF expand failed: {}", e))?;
    Ok(output)
}

fn sha256_hash(data: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

/// Constant-time byte comparison to prevent timing attacks.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn base64_encode(data: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn base64_decode(s: &str) -> anyhow::Result<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(|e| anyhow::anyhow!("Base64 decode failed: {}", e))
}

/// Write data to `path` atomically by writing to a temporary file first and then
/// renaming it into place. This prevents corruption if the process crashes during
/// the write.
fn atomic_write(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let tmp_path = path.with_extension("json.tmp");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&tmp_path)?;
        // A temporary file left by an older version may have broader access.
        #[cfg(unix)]
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(data)?;
        // Flush to disk before the rename; otherwise a power loss can leave
        // the rename durable but the data truncated.
        file.sync_all()?;
    }
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(state: &mut CryptoState, password: &str) -> anyhow::Result<()> {
        let (config, dek) = create_auth_material(password)?;
        state.install_setup(password, config, dek)
    }

    fn verify_and_unlock(state: &mut CryptoState, password: &str) -> anyhow::Result<bool> {
        match state.plan_verify(password) {
            VerifyPlan::Uninitialized => anyhow::bail!("No password configured"),
            VerifyPlan::Verified { .. } => Ok(true),
            VerifyPlan::Derive { config, generation } => {
                let Some(dek) = verify_password(&config, password)? else {
                    return Ok(false);
                };
                Ok(state.finish_derived_verify(&config, generation, password, dek))
            }
        }
    }

    fn change_password(
        state: &mut CryptoState,
        old_password: &str,
        new_password: &str,
    ) -> anyhow::Result<()> {
        let config = state
            .auth_config_snapshot()
            .ok_or_else(|| anyhow::anyhow!("No password configured"))?;
        let Some(dek) = verify_password(&config, old_password)? else {
            anyhow::bail!("Old password is incorrect");
        };
        let new_config = rewrap_auth_config(&dek, new_password)?;
        state.install_changed_password(new_password, new_config, dek)
    }

    #[cfg(unix)]
    #[test]
    fn auth_config_is_private_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let mut state = CryptoState::load(dir.path()).unwrap();
        setup(&mut state, "fixture-password").unwrap();
        let mode = std::fs::metadata(dir.path().join("auth.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);

        std::fs::set_permissions(
            dir.path().join("auth.json"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        CryptoState::load(dir.path()).unwrap();
        let mode = std::fs::metadata(dir.path().join("auth.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }

    const LEGACY_DEK: &[u8; DEK_LEN] = include_bytes!("../tests/fixtures/dek.bin");
    const LEGACY_TEXT: &str = include_str!("../tests/fixtures/text.enc");
    const LEGACY_BLOB: &[u8] = include_bytes!("../tests/fixtures/blob.enc");

    // These bytes were written by aes-gcm 0.10.3, before the dependency migration.
    #[test]
    fn legacy_ciphertext_and_auth_remain_readable() {
        assert_eq!(
            decrypt_text(LEGACY_DEK, LEGACY_TEXT).unwrap(),
            "legacy ciphertext 🦀"
        );
        assert_eq!(
            decrypt_blob(LEGACY_DEK, LEGACY_BLOB).unwrap(),
            b"\x00\xfflegacy blob"
        );
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("auth.json"),
            include_bytes!("../tests/fixtures/auth.json"),
        )
        .unwrap();
        let mut state = CryptoState::load(dir.path()).unwrap();
        assert!(verify_and_unlock(&mut state, "fixture-password").unwrap());
        assert_eq!(state.get_dek().unwrap(), *LEGACY_DEK);
        change_password(&mut state, "fixture-password", "replacement-password").unwrap();
        let mut reopened = CryptoState::load(dir.path()).unwrap();
        assert!(verify_and_unlock(&mut reopened, "replacement-password").unwrap());
        assert_eq!(reopened.get_dek().unwrap(), *LEGACY_DEK);
    }

    #[test]
    fn ciphertext_rejects_tampering_and_truncation() {
        let payload = base64_decode(LEGACY_TEXT.strip_prefix(ENC_TEXT_PREFIX).unwrap()).unwrap();
        for index in [0, NONCE_LEN, payload.len() - 1] {
            let mut tampered = payload.clone();
            tampered[index] ^= 1;
            assert!(decrypt_text(
                LEGACY_DEK,
                &format!("{ENC_TEXT_PREFIX}{}", base64_encode(&tampered))
            )
            .is_err());
            let mut blob = ENC_BLOB_MAGIC.to_vec();
            blob.extend_from_slice(&tampered);
            assert!(decrypt_blob(LEGACY_DEK, &blob).is_err());
        }
        for len in 0..NONCE_LEN + TAG_LEN {
            assert!(decrypt_text(
                LEGACY_DEK,
                &format!("{ENC_TEXT_PREFIX}{}", base64_encode(&payload[..len]))
            )
            .is_err());
            let mut blob = ENC_BLOB_MAGIC.to_vec();
            blob.extend_from_slice(&payload[..len]);
            assert!(decrypt_blob(LEGACY_DEK, &blob).is_err());
        }
        assert!(decrypt_text(LEGACY_DEK, "ENC:1:!").is_err());
    }

    #[test]
    fn tampered_legacy_auth_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut config: AuthConfig =
            serde_json::from_str(include_str!("../tests/fixtures/auth.json")).unwrap();
        let mut encrypted = base64_decode(&config.encrypted_dek).unwrap();
        encrypted[0] ^= 1;
        config.encrypted_dek = base64_encode(&encrypted);
        std::fs::write(
            dir.path().join("auth.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        let mut state = CryptoState::load(dir.path()).unwrap();
        assert!(verify_and_unlock(&mut state, "fixture-password").is_err());
        assert!(!state.is_unlocked());
    }

    #[test]
    fn encryption_uses_fresh_random_nonces() {
        let first = encrypt_text(LEGACY_DEK, "same plaintext").unwrap();
        let second = encrypt_text(LEGACY_DEK, "same plaintext").unwrap();
        assert_ne!(first, second);
        assert_ne!(
            encrypt_blob(LEGACY_DEK, b"same").unwrap(),
            encrypt_blob(LEGACY_DEK, b"same").unwrap()
        );
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let mut a = CryptoState::load(a.path()).unwrap();
        let mut b = CryptoState::load(b.path()).unwrap();
        setup(&mut a, "same-password").unwrap();
        setup(&mut b, "same-password").unwrap();
        assert_ne!(a.get_dek(), b.get_dek());
        assert_ne!(
            a.auth_config.as_ref().unwrap().argon2_salt,
            b.auth_config.as_ref().unwrap().argon2_salt
        );
        assert_ne!(
            a.auth_config.as_ref().unwrap().dek_nonce,
            b.auth_config.as_ref().unwrap().dek_nonce
        );
    }

    // Invalid persisted nonces must return errors instead of panicking on unlock.
    #[test]
    fn malformed_auth_nonce_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = CryptoState::load(dir.path()).unwrap();
        setup(&mut state, "fixture-password").unwrap();
        state.lock();
        for len in [0, NONCE_LEN - 1, NONCE_LEN, NONCE_LEN + 1] {
            state.auth_config.as_mut().unwrap().dek_nonce = base64_encode(&vec![0; len]);
            assert!(verify_and_unlock(&mut state, "fixture-password").is_err());
        }
    }

    #[test]
    fn test_text_encrypt_decrypt_roundtrip() {
        let mut dek = [0u8; DEK_LEN];
        rand::rng().fill_bytes(&mut dek);

        let plaintext = "Hello, clipboard!";
        let encrypted = encrypt_text(&dek, plaintext).unwrap();
        assert!(encrypted.starts_with(ENC_TEXT_PREFIX));
        assert_ne!(encrypted, plaintext);

        let decrypted = decrypt_text(&dek, &encrypted).unwrap();
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn test_plaintext_passthrough() {
        let dek = [0u8; DEK_LEN];
        let plaintext = "not encrypted";
        let result = decrypt_text(&dek, plaintext).unwrap();
        assert_eq!(result, plaintext);
    }

    #[test]
    fn test_blob_encrypt_decrypt_roundtrip() {
        let mut dek = [0u8; DEK_LEN];
        rand::rng().fill_bytes(&mut dek);

        let data = b"binary blob data here";
        let encrypted = encrypt_blob(&dek, data).unwrap();
        assert!(encrypted.starts_with(ENC_BLOB_MAGIC));

        let decrypted = decrypt_blob(&dek, &encrypted).unwrap();
        assert_eq!(decrypted, data);
    }

    #[test]
    fn test_raw_blob_passthrough() {
        let dek = [0u8; DEK_LEN];
        let raw = b"\x89PNG\r\n\x1a\n";
        let result = decrypt_blob(&dek, raw).unwrap();
        assert_eq!(result, raw);
    }

    #[test]
    fn test_wrong_key_fails_decrypt() {
        let mut dek1 = [0u8; DEK_LEN];
        let mut dek2 = [0u8; DEK_LEN];
        rand::rng().fill_bytes(&mut dek1);
        rand::rng().fill_bytes(&mut dek2);

        let encrypted = encrypt_text(&dek1, "secret").unwrap();
        let result = decrypt_text(&dek2, &encrypted);
        assert!(result.is_err());
    }

    #[test]
    fn test_setup_and_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = CryptoState::load(dir.path()).unwrap();

        assert!(!state.is_initialized());
        assert!(!state.is_unlocked());

        setup(&mut state, "test-password-123").unwrap();
        assert!(state.is_initialized());
        assert!(state.is_unlocked());

        // Lock
        state.lock();
        assert!(state.is_initialized());
        assert!(!state.is_unlocked());

        // Unlock with correct password
        assert!(verify_and_unlock(&mut state, "test-password-123").unwrap());
        assert!(state.is_unlocked());

        // Lock and try wrong password
        state.lock();
        assert!(!verify_and_unlock(&mut state, "wrong-password").unwrap());
        assert!(!state.is_unlocked());
    }

    #[test]
    fn test_wrong_password_rejected_while_unlocked() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = CryptoState::load(dir.path()).unwrap();

        setup(&mut state, "test-password-123").unwrap();
        assert!(state.is_unlocked());

        // A wrong password must be rejected on the cached fast path too,
        // and must not lock the server.
        assert!(!verify_and_unlock(&mut state, "wrong-password").unwrap());
        assert!(state.is_unlocked());
        assert!(verify_and_unlock(&mut state, "test-password-123").unwrap());
    }

    #[test]
    fn test_change_password() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = CryptoState::load(dir.path()).unwrap();

        setup(&mut state, "old-password").unwrap();
        let dek_before = state.get_dek().unwrap();

        change_password(&mut state, "old-password", "new-password").unwrap();
        let dek_after = state.get_dek().unwrap();

        // DEK should be the same after password change
        assert_eq!(dek_before, dek_after);

        // Old password should no longer work
        state.lock();
        assert!(!verify_and_unlock(&mut state, "old-password").unwrap());

        // New password should work
        assert!(verify_and_unlock(&mut state, "new-password").unwrap());
    }
}
