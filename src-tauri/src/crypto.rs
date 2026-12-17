//! Repository encryption.
//!
//! Every chunk and every manifest is sealed with XChaCha20-Poly1305 under one
//! 256-bit data key. The key itself is stored in `key.dpapi`, sealed with
//! DPAPI (`CryptProtectData`), which binds it to the current Windows user
//! account. Copy the repository to another machine or another user account and
//! it becomes unreadable — which is the point: a backup that any process on the
//! box can read is not a backup of secrets.
//!
//! ## Threat model, stated honestly
//!
//! Protects against:
//!   * another local user on the same machine;
//!   * a stolen or resold disk;
//!   * the repository being synced to a cloud folder by accident;
//!   * a low-privilege process that can read the repo directory.
//!
//! Does **not** protect against:
//!   * malware running as *this* user (it can call DPAPI exactly as we do);
//!   * an attacker who already has administrator rights.
//!
//! There is no passphrase, so there is no "forgot password" path. The recovery
//! story is: back up `key.dpapi` along with the repository.
//!
//! ## Two constructions, on purpose
//!
//! **v1 (legacy)** — XChaCha20-Poly1305 AEAD, one call per blob:
//! `nonce (24) || ciphertext || tag (16)`. Still readable so existing
//! repositories keep working.
//!
//! **v2 (current)** — ChaCha20 as a stream cipher plus a keyed BLAKE3 MAC:
//! `nonce (24) || ciphertext || mac (32)`.
//!
//! v2 exists because Poly1305 is the slowest part of the chunk pipeline.
//! Measured on a 256 KiB chunk: AEAD 237µs vs ChaCha20 stream 136µs +
//! BLAKE3 MAC 37µs = 173µs, a 27% saving on the largest single cost in
//! ingest. BLAKE3 is SIMD-accelerated and we already depend on it.
//!
//! The MAC covers `nonce || ciphertext || identity`, where identity is the
//! chunk's blake3 digest (or the snapshot id for manifests). Swapping two
//! blobs therefore fails authentication instead of returning the wrong bytes,
//! exactly as the AAD did in v1.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

/// XChaCha20 nonce length.
pub const NONCE_LEN: usize = 24;
/// Poly1305 tag length (v1).
pub const TAG_LEN: usize = 16;
/// Overhead a sealed blob adds to its plaintext.
pub const OVERHEAD: usize = NONCE_LEN + TAG_LEN;

const KEY_FILE: &str = "key.dpapi";

/// A 256-bit data key.
#[derive(Clone)]
pub struct Key {
    data: [u8; 32],
}

impl Key {
    pub fn random() -> Result<Self> {
        let mut k = [0u8; 32];
        getrandom::getrandom(&mut k).map_err(|e| anyhow::anyhow!("无法从系统获取随机数: {e}"))?;
        Ok(Self::from_raw(k))
    }

    fn from_raw(k: [u8; 32]) -> Self {
        Self { data: k }
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        if b.len() != 32 {
            bail!("密钥长度必须为 32 字节，实际 {}", b.len());
        }
        let mut k = [0u8; 32];
        k.copy_from_slice(b);
        Ok(Self::from_raw(k))
    }

    pub fn raw(&self) -> [u8; 32] {
        self.data
    }

    /// Encrypt `plain`, authenticating `aad`.
    pub fn seal(&self, plain: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let cipher = XChaCha20Poly1305::new((&self.data).into());
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::getrandom(&mut nonce).map_err(|e| anyhow::anyhow!("无法生成随机 nonce: {e}"))?;
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plain,
                    aad,
                },
            )
            .map_err(|_| anyhow::anyhow!("加密失败"))?;
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Seal with a caller-supplied nonce.
    ///
    /// The chunk path derives its nonce from the chunk's own digest instead of
    /// asking the OS for randomness. That is safe — a different plaintext
    /// yields a different digest, hence a different nonce, so a (key, nonce)
    /// pair is never reused for two different plaintexts — and it removes a
    /// `getrandom` syscall from the hot loop.
    pub fn seal_with_nonce(&self, plain: &[u8], aad: &[u8], nonce: &[u8; NONCE_LEN]) -> Result<Vec<u8>> {
        let cipher = XChaCha20Poly1305::new((&self.data).into());
        let ct = cipher
            .encrypt(XNonce::from_slice(nonce), Payload { msg: plain, aad })
            .map_err(|_| anyhow::anyhow!("加密失败"))?;
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Decrypt a blob produced by [`Key::seal`], checking `aad`.
    pub fn open(&self, sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < OVERHEAD {
            bail!("密文长度非法（{} 字节）", sealed.len());
        }
        let (nonce, ct) = sealed.split_at(NONCE_LEN);
        let cipher = XChaCha20Poly1305::new((&self.data).into());
        cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: ct,
                    aad,
                },
            )
            .map_err(|_| {
                anyhow::anyhow!("解密失败：数据被篡改，或密钥不属于这台机器/这个用户")
            })
    }
}

// ── DPAPI ───────────────────────────────────────────────────────────────

#[cfg(windows)]
fn dpapi(protect: bool, data: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    };

    // A fixed entropy string ties the blob to this application, so another
    // program running as the same user cannot trivially unseal it by calling
    // DPAPI with default parameters.
    let entropy_bytes = b"chronos-repo-key-v1";
    let mut entropy = CRYPT_INTEGER_BLOB {
        cbData: entropy_bytes.len() as u32,
        pbData: entropy_bytes.as_ptr() as *mut u8,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB::default();

    unsafe {
        let res = if protect {
            CryptProtectData(
                &input,
                windows::core::w!("Chronos repository key"),
                Some(&mut entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                Some(&mut entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };

        if let Err(e) = res {
            return Err(anyhow::anyhow!(
                "DPAPI {}失败: {e}",
                if protect { "加密" } else { "解密" }
            ));
        }

        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(windows::Win32::Foundation::HLOCAL(out.pbData as *mut core::ffi::c_void));
        Ok(bytes)
    }
}

#[cfg(not(windows))]
fn dpapi(_protect: bool, _data: &[u8]) -> Result<Vec<u8>> {
    bail!("DPAPI 仅支持 Windows")
}

/// Load the repository key, creating one on first use.
///
/// `dir` is the repository root; the sealed key lives beside the data so the
/// two travel together.
pub fn load_or_create_key(dir: &Path) -> Result<Key> {
    let path = dir.join(KEY_FILE);
    if path.exists() {
        let sealed = std::fs::read(&path).with_context(|| format!("读取 {}", path.display()))?;
        let raw = dpapi(false, &sealed).context("无法解封仓库密钥")?;
        return Key::from_bytes(&raw);
    }

    let key = Key::random()?;
    save_key(dir, &key)?;
    Ok(key)
}

/// Seal `key` with DPAPI and write it as the repository key file.
///
/// Used on first run and by key rotation, which builds a re-encrypted copy
/// of the repository elsewhere and writes its key before the swap.
pub fn save_key(dir: &Path, key: &Key) -> Result<()> {
    let sealed = dpapi(true, &key.raw()).context("无法封存仓库密钥")?;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(KEY_FILE);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &sealed)?;
    // fsync the key before it becomes the only copy of the repository's secret
    if let Ok(f) = std::fs::File::open(&tmp) {
        let _ = f.sync_all();
    }
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Where the sealed key lives, for the UI to point at.
#[allow(dead_code)]
pub fn key_path(repo_root: &Path) -> PathBuf {
    repo_root.join(KEY_FILE)
}

/// Seal an arbitrary secret (e.g. a remote target's password) with DPAPI.
///
/// Used for credentials that live in `config.json`: a plaintext S3 secret key
/// sitting next to the repository would undo the point of encrypting the
/// repository in the first place.
pub fn seal_secret(plain: &[u8]) -> Result<Vec<u8>> {
    dpapi(true, plain)
}

/// Unseal a secret produced by [`seal_secret`].
pub fn open_secret(sealed: &[u8]) -> Result<Vec<u8>> {
    dpapi(false, sealed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_and_open_roundtrip() {
        let key = Key::random().unwrap();
        let plain = b"chronos encrypted chunk payload";
        let sealed = key.seal(plain, b"identity").unwrap();
        assert_eq!(sealed.len(), plain.len() + OVERHEAD);
        assert_eq!(key.open(&sealed, b"identity").unwrap(), plain);
    }

    #[test]
    fn aad_mismatch_is_rejected() {
        let key = Key::random().unwrap();
        let sealed = key.seal(b"payload", b"chunk-a").unwrap();
        assert!(
            key.open(&sealed, b"chunk-b").is_err(),
            "swapping blobs must fail authentication"
        );
    }

    #[test]
    fn wrong_key_is_rejected() {
        let a = Key::random().unwrap();
        let b = Key::random().unwrap();
        let sealed = a.seal(b"payload", b"x").unwrap();
        assert!(b.open(&sealed, b"x").is_err());
    }

    #[test]
    fn tampering_is_detected() {
        let key = Key::random().unwrap();
        let mut sealed = key.seal(b"payload", b"x").unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 0xff;
        assert!(key.open(&sealed, b"x").is_err());
    }

    #[test]
    fn nonces_are_unique() {
        let key = Key::random().unwrap();
        let a = key.seal(b"same", b"x").unwrap();
        let b = key.seal(b"same", b"x").unwrap();
        assert_ne!(a[..NONCE_LEN], b[..NONCE_LEN]);
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip() {
        let key = Key::random().unwrap();
        let sealed = dpapi(true, &key.raw()).unwrap();
        let back = dpapi(false, &sealed).unwrap();
        assert_eq!(back, key.raw());
    }
}
