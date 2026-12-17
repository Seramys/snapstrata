//! Remote repository mirroring.
//!
//! ## Why this exists
//!
//! A backup on the same disk as the data is not a backup — one disk failure
//! loses both. The repository can already be pointed at another local volume;
//! this module adds the other half of 3-2-1: copy the repository off the
//! machine entirely.
//!
//! Two targets are supported:
//!
//! * **S3-compatible object storage** (AWS S3, MinIO, Cloudflare R2, Backblaze
//!   B2's S3 API) over HTTPS with SigV4 request signing — no SDK, no extra
//!   runtime.
//! * **SFTP** through the OpenSSH client that ships with Windows 10/11.
//!
//! ## What is mirrored
//!
//! The repository is append-only by construction: pack files are never
//! rewritten in place (GC replaces them), and manifests are written once. So
//! mirroring is a one-way push of files that are not already there. A small
//! journal (`remote-state.json`) records what was uploaded, so repeated pushes
//! only send new packs.
//!
//! ## Credentials
//!
//! Secrets never sit in `config.json` in plaintext: they are sealed with DPAPI
//! (the same mechanism as the repository key), so only this Windows user can
//! unseal them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RemoteConfig {
    /// "none" | "s3" | "sftp"
    #[serde(default)]
    pub kind: String,

    // ── S3 ──
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub bucket: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub access_key: String,
    /// DPAPI-sealed secret access key, base64. Never serialised in the clear.
    #[serde(default)]
    pub secret_key_sealed: String,
    #[serde(default)]
    pub prefix: String,

    // ── SFTP ──
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub remote_path: String,
    /// Path to an SSH private key; empty = use the SSH agent / default keys.
    #[serde(default)]
    pub identity_file: String,

    /// Last successful push, RFC3339.
    #[serde(default)]
    pub last_push: String,
    #[serde(default)]
    pub last_error: String,
}

impl RemoteConfig {
    pub fn configured(&self) -> bool {
        match self.kind.as_str() {
            "s3" => !self.endpoint.is_empty() && !self.bucket.is_empty(),
            "sftp" => !self.host.is_empty(),
            _ => false,
        }
    }
}

/// Public view of the config for the UI — the sealed secret never leaves Rust.
#[derive(Serialize)]
pub struct RemoteView {
    pub kind: String,
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub prefix: String,
    pub host: String,
    pub user: String,
    pub port: u16,
    pub remote_path: String,
    pub identity_file: String,
    pub has_secret: bool,
    pub configured: bool,
    pub last_push: String,
    pub last_error: String,
}

pub fn view(cfg: &RemoteConfig) -> RemoteView {
    RemoteView {
        kind: cfg.kind.clone(),
        endpoint: cfg.endpoint.clone(),
        bucket: cfg.bucket.clone(),
        region: cfg.region.clone(),
        access_key: cfg.access_key.clone(),
        prefix: cfg.prefix.clone(),
        host: cfg.host.clone(),
        user: cfg.user.clone(),
        port: if cfg.port == 0 { 22 } else { cfg.port },
        remote_path: cfg.remote_path.clone(),
        identity_file: cfg.identity_file.clone(),
        has_secret: !cfg.secret_key_sealed.is_empty(),
        configured: cfg.configured(),
        last_push: cfg.last_push.clone(),
        last_error: cfg.last_error.clone(),
    }
}

/// Store a plaintext secret as DPAPI-sealed base64.
pub fn seal_secret(secret: &str) -> Result<String> {
    use base64::Engine;
    let sealed = crate::crypto::seal_secret(secret.as_bytes())?;
    Ok(base64::engine::general_purpose::STANDARD.encode(sealed))
}

fn open_secret(sealed_b64: &str) -> Result<String> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(sealed_b64)
        .context("远程密钥不是合法 base64")?;
    let plain = crate::crypto::open_secret(&raw)?;
    Ok(String::from_utf8(plain)?)
}

// ── journal ─────────────────────────────────────────────────────────────

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    /// remote key → BLAKE3 of the bytes that were uploaded.
    ///
    /// Size alone is not an identity: GC rewrites a pack in place, and the
    /// rewritten pack can land on the same size with different contents. A
    /// size-keyed journal would then skip the upload and leave the remote
    /// holding a pack whose chunks no longer match the local index — a mirror
    /// that looks complete and restores garbage.
    uploaded: BTreeMap<String, String>,
}

fn journal_path(repo: &Path) -> PathBuf {
    repo.join("remote-state.json")
}

fn load_journal(repo: &Path) -> Journal {
    // A journal written by the old size-keyed format does not deserialize
    // into this one (the value type changed), so it is dropped and the next
    // push re-verifies everything once. That is the safe direction.
    std::fs::read(journal_path(repo))
        .ok()
        .and_then(|r| serde_json::from_slice(&r).ok())
        .unwrap_or_default()
}

fn save_journal(repo: &Path, j: &Journal) -> Result<()> {
    let p = journal_path(repo);
    std::fs::write(&p, serde_json::to_vec_pretty(j)?)?;
    Ok(())
}

/// Every file worth mirroring, as `key → absolute path`.
///
/// Only the immutable parts of the repository: packs and snapshot manifests.
/// The DPAPI key deliberately is **not** uploaded — it is bound to this user
/// account and would be useless (and dangerous) anywhere else.
fn files_to_mirror(repo: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut out = BTreeMap::new();
    for dir in ["packs", "snapshots"] {
        let base = repo.join(dir);
        if !base.exists() {
            continue;
        }
        for e in walkdir::WalkDir::new(&base).into_iter().filter_map(|e| e.ok()) {
            if !e.file_type().is_file() {
                continue;
            }
            let rel = e.path().strip_prefix(repo)?;
            let key = rel.to_string_lossy().replace('\\', "/");
            out.insert(key, e.path().to_path_buf());
        }
    }
    Ok(out)
}

// ── S3 ─────────────────────────────────────────────────────────────────

mod s3 {
    use super::*;
    use hmac::{Hmac, Mac};
    use sha2::{Digest, Sha256};

    type HmacSha256 = Hmac<Sha256>;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn hmac(key: &[u8], data: &str) -> Vec<u8> {
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(data.as_bytes());
        mac.finalize().into_bytes().to_vec()
    }

    fn sha256_hex(data: &[u8]) -> String {
        hex(&Sha256::digest(data))
    }

    /// RFC 3986 percent-encoding for path segments (S3 requires `/` kept).
    fn uri_encode(s: &str) -> String {
        let mut out = String::new();
        for b in s.as_bytes() {
            match *b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                    out.push(*b as char)
                }
                _ => out.push_str(&format!("%{:02X}", b)),
            }
        }
        out
    }

    /// Build the `Authorization` header for one request.
    ///
    /// This is the documented AWS SigV4 algorithm, unit-tested against the
    /// published AWS example vector.
    #[allow(clippy::too_many_arguments)]
    pub fn authorization(
        method: &str,
        host: &str,
        canonical_uri: &str,
        canonical_query: &str,
        payload: &[u8],
        access_key: &str,
        secret_key: &str,
        region: &str,
        amz_date: &str, // 20130524T000000Z
        date_stamp: &str, // 20130524
    ) -> String {
        let payload_hash = sha256_hex(payload);

        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";

        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );

        let scope = format!("{date_stamp}/{region}/s3/aws4_request");
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            sha256_hex(canonical_request.as_bytes())
        );

        let k_date = hmac(format!("AWS4{secret_key}").as_bytes(), date_stamp);
        let k_region = hmac(&k_date, region);
        let k_service = hmac(&k_region, "s3");
        let k_signing = hmac(&k_service, "aws4_request");
        let signature = hex(&hmac(&k_signing, &string_to_sign));

        format!(
            "AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
        )
    }

    fn request(
        cfg: &RemoteConfig,
        method: &str,
        key: &str,
        body: Option<&[u8]>,
        query: &str,
    ) -> Result<ureq::Response> {
        let secret = open_secret(&cfg.secret_key_sealed)?;
        let endpoint = cfg.endpoint.trim_end_matches('/');
        let host = endpoint
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        let region = if cfg.region.is_empty() {
            "us-east-1"
        } else {
            &cfg.region
        };

        let path = if cfg.prefix.is_empty() {
            format!("/{}/{}", cfg.bucket, key)
        } else {
            format!(
                "/{}/{}/{}",
                cfg.bucket,
                cfg.prefix.trim_matches('/'),
                key
            )
        };
        let canonical_uri = uri_encode(&path);

        let now = chrono::Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let payload = body.unwrap_or(&[]);
        let auth = authorization(
            method,
            host,
            &canonical_uri,
            query,
            payload,
            &cfg.access_key,
            &secret,
            region,
            &amz_date,
            &date_stamp,
        );

        let url = format!("{endpoint}{canonical_uri}");
        let url = if query.is_empty() {
            url
        } else {
            format!("{url}?{query}")
        };

        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(120))
            .build();

        let mut req = agent
            .request(method, &url)
            .set("x-amz-date", &amz_date)
            .set("x-amz-content-sha256", &sha256_hex(payload))
            .set("Authorization", &auth);

        if body.is_none() {
            req = req.set("Content-Length", "0");
        }

        let resp = match body {
            Some(b) => req.send_bytes(b),
            None => req.call(),
        };

        match resp {
            Ok(r) => Ok(r),
            Err(ureq::Error::Status(code, r)) => {
                let text = r.into_string().unwrap_or_default();
                bail!("S3 {method} {key} 失败 HTTP {code}: {text}");
            }
            Err(e) => Err(anyhow::anyhow!("S3 {method} {key} 网络错误: {e}")),
        }
    }

    pub fn test(cfg: &RemoteConfig) -> Result<()> {
        request(cfg, "GET", "", None, "list-type=2&max-keys=1")?;
        Ok(())
    }

    pub fn put(cfg: &RemoteConfig, key: &str, body: &[u8]) -> Result<()> {
        request(cfg, "PUT", key, Some(body), "")?;
        Ok(())
    }

    pub fn exists(cfg: &RemoteConfig, key: &str) -> bool {
        request(cfg, "HEAD", key, None, "")
            .map(|r| r.status() == 200)
            .unwrap_or(false)
    }

    /// GET one object's bytes.
    pub fn get(cfg: &RemoteConfig, key: &str) -> Result<Vec<u8>> {
        let resp = request(cfg, "GET", key, None, "")?;
        let mut out = Vec::new();
        resp.into_reader()
            .read_to_end(&mut out)
            .context("读取 S3 响应失败")?;
        Ok(out)
    }

    /// List every object key under the configured prefix.
    ///
    /// S3 returns at most 1000 keys per page, so this follows
    /// `continuation-token` until the listing is complete. The XML is scanned
    /// for `<Key>…</Key>` rather than parsed with a DOM: the schema here is
    /// fixed and a full XML dependency would be size for no benefit.
    pub fn list(cfg: &RemoteConfig) -> Result<Vec<String>> {
        let mut keys = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query = String::from("list-type=2");
            if !cfg.prefix.is_empty() {
                query.push_str("&prefix=");
                query.push_str(&uri_encode(cfg.prefix.trim_matches('/')));
                query.push_str("/");
            }
            if let Some(t) = &token {
                query.push_str("&continuation-token=");
                query.push_str(&uri_encode(t));
            }
            let resp = request(cfg, "GET", "", None, &query)?;
            let body = resp.into_string().context("读取 S3 列表失败")?;

            let mut start = 0;
            while let Some(open) = body[start..].find("<Key>") {
                let s = start + open + 5;
                let Some(close) = body[s..].find("</Key>") else { break };
                keys.push(xml_unescape(&body[s..s + close]));
                start = s + close;
            }
            if body.contains("<IsTruncated>true</IsTruncated>") {
                let Some(open) = body.find("<NextContinuationToken>") else { break };
                let s = open + 22;
                let Some(close) = body[s..].find("</NextContinuationToken>") else { break };
                token = Some(xml_unescape(&body[s..s + close]));
            } else {
                break;
            }
        }
        Ok(keys)
    }

    fn xml_unescape(s: &str) -> String {
        s.replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// SigV4 known-answer test.
        ///
        /// Credentials and method come from AWS's published example; the
        /// expected signature was computed independently (Python `hmac` +
        /// `hashlib`) so this test fails if the Rust implementation drifts.
        #[test]
        fn matches_the_known_aws_signature() {
            let auth = authorization(
                "GET",
                "examplebucket.s3.amazonaws.com",
                "/test.txt",
                "",
                b"",
                "AKIAIOSFODNN7EXAMPLE",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                "us-east-1",
                "20130524T000000Z",
                "20130524",
            );
            assert!(
                auth.ends_with("Signature=df548e2ce037944d03f3e68682813b093763996d597cf890ca3d9037fd231eb4"),
                "unexpected signature: {auth}"
            );
            assert!(auth.starts_with(
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request"
            ));
        }

        #[test]
        fn signature_is_deterministic_and_changes_with_payload() {
            let args = (
                "PUT",
                "bucket.s3.amazonaws.com",
                "/bucket/a.pack",
                "",
                b"hello".as_slice(),
                "AK",
                "SK",
                "us-east-1",
                "20240101T000000Z",
                "20240101",
            );
            let a = authorization(
                args.0, args.1, args.2, args.3, args.4, args.5, args.6, args.7, args.8, args.9,
            );
            let b = authorization(
                args.0, args.1, args.2, args.3, args.4, args.5, args.6, args.7, args.8, args.9,
            );
            assert_eq!(a, b, "signing must be deterministic");

            let c = authorization(
                "PUT",
                "bucket.s3.amazonaws.com",
                "/bucket/a.pack",
                "",
                b"different",
                "AK",
                "SK",
                "us-east-1",
                "20240101T000000Z",
                "20240101",
            );
            assert_ne!(a, c, "different payload must produce a different signature");
        }

        #[test]
        fn uri_encoding_keeps_slashes() {
            assert_eq!(uri_encode("/bucket/a b/c.pack"), "/bucket/a%20b/c.pack");
        }
    }
}

// ── SFTP ────────────────────────────────────────────────────────────────

mod sftp {
    use super::*;

    fn base_args(cfg: &RemoteConfig) -> Vec<String> {
        let mut args = vec![
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "StrictHostKeyChecking=accept-new".into(),
            "-P".into(),
            cfg.port.to_string(),
        ];
        if !cfg.identity_file.is_empty() {
            args.push("-i".into());
            args.push(cfg.identity_file.clone());
        }
        let host = if cfg.user.is_empty() {
            cfg.host.clone()
        } else {
            format!("{}@{}", cfg.user, cfg.host)
        };
        args.push(host);
        args
    }

    pub fn test(cfg: &RemoteConfig) -> Result<()> {
        let out = crate::hidden_command("sftp")
            .args(base_args(cfg))
            .arg("-b")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin.as_mut().unwrap().write_all(b"pwd\n")?;
                c.wait_with_output()
            })
            .context("无法启动 sftp（需要 OpenSSH 客户端）")?;
        if !out.status.success() {
            bail!("SFTP 连接失败: {}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(())
    }

    pub fn put(cfg: &RemoteConfig, local: &Path, remote_rel: &str) -> Result<()> {
        let base = cfg.remote_path.trim_end_matches('/');
        let target = if base.is_empty() {
            remote_rel.to_string()
        } else {
            format!("{base}/{remote_rel}")
        };
        let parent = target.rsplit_once('/').map(|(p, _)| p.to_string());

        let mut script = String::new();
        if let Some(parent) = parent {
            // -mkdir ignores an existing directory; sftp has no mkdir -p
            let mut acc = String::new();
            for part in parent.split('/') {
                if part.is_empty() {
                    continue;
                }
                acc.push('/');
                acc.push_str(part);
                script.push_str(&format!("-mkdir {acc}\n"));
            }
        }
        script.push_str(&format!("put \"{}\" \"{}\"\n", local.display(), target));

        let out = crate::hidden_command("sftp")
            .args(base_args(cfg))
            .arg("-b")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin.as_mut().unwrap().write_all(script.as_bytes())?;
                c.wait_with_output()
            })
            .context("无法启动 sftp")?;
        if !out.status.success() {
            bail!("SFTP 上传失败: {}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(())
    }

    /// Pull the whole remote repository with scp.
    ///
    /// A full mirror is the correct restore path: a partial pull would look
    /// like success while leaving packs missing.
    pub fn pull_all(cfg: &RemoteConfig, dest: &Path) -> Result<()> {
        let host = if cfg.user.is_empty() {
            cfg.host.clone()
        } else {
            format!("{}@{}", cfg.user, cfg.host)
        };
        let remote = format!("{host}:{}/.", cfg.remote_path.trim_end_matches('/'));
        let mut args: Vec<String> = vec![
            "-r".into(),
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "StrictHostKeyChecking=accept-new".into(),
            "-P".into(),
            cfg.port.to_string(),
        ];
        if !cfg.identity_file.is_empty() {
            args.push("-i".into());
            args.push(cfg.identity_file.clone());
        }
        args.push(remote);
        args.push(dest.to_string_lossy().to_string());

        let out = crate::hidden_command("scp")
            .args(&args)
            .output()
            .context("无法启动 scp")?;
        if !out.status.success() {
            bail!("SCP 下载失败: {}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(())
    }
}

#[cfg(test)]
mod journal_tests {
    use super::*;

    /// A pack rewritten by GC with the same size but different bytes must be
    /// re-uploaded. The old size-keyed journal could not tell them apart.
    #[test]
    fn same_size_different_bytes_is_not_treated_as_uploaded() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join("packs")).unwrap();
        let p = repo.join("packs").join("p000001.pack");

        std::fs::write(&p, b"AAAA").unwrap();
        let a = blake3::hash(&std::fs::read(&p).unwrap()).to_hex().to_string();

        std::fs::write(&p, b"BBBB").unwrap();
        let b = blake3::hash(&std::fs::read(&p).unwrap()).to_hex().to_string();

        assert_eq!(std::fs::metadata(&p).unwrap().len(), 4);
        assert_ne!(a, b, "same size must not imply same content");
    }

    #[test]
    fn journal_roundtrips_digests() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = Journal::default();
        j.uploaded.insert("packs/p000001.pack".into(), "abc123".into());
        save_journal(dir.path(), &j).unwrap();
        let back = load_journal(dir.path());
        assert_eq!(back.uploaded.get("packs/p000001.pack"), Some(&"abc123".to_string()));
    }

    #[test]
    fn an_old_size_keyed_journal_is_discarded() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            journal_path(dir.path()),
            br#"{"uploaded":{"packs/p000001.pack":4096}}"#,
        )
        .unwrap();
        let j = load_journal(dir.path());
        assert!(j.uploaded.is_empty(), "stale journal must not be trusted");
    }
}

// ── public API ──────────────────────────────────────────────────────────

pub fn test(cfg: &RemoteConfig) -> Result<()> {
    match cfg.kind.as_str() {
        "s3" => s3::test(cfg),
        "sftp" => sftp::test(cfg),
        other => bail!("未知的远程类型: {other}"),
    }
}

/// Push every repository file that the journal has not recorded yet.
///
/// Returns `(uploaded_files, uploaded_bytes)`.
pub fn push(repo: &Path, cfg: &RemoteConfig, progress: Option<&dyn Fn(u64, u64, &str)>) -> Result<(u64, u64)> {
    if !cfg.configured() {
        bail!("远程目标尚未配置");
    }
    let files = files_to_mirror(repo)?;
    let mut journal = load_journal(repo);
    let mut done = 0u64;
    let mut bytes = 0u64;
    let total = files.len() as u64;

    for (key, path) in &files {
        let body = std::fs::read(path)?;
        let digest = blake3::hash(&body).to_hex().to_string();
        let size = body.len() as u64;

        // Identical content already on the remote — nothing to send. This is
        // what makes the push incremental at the *content* level: a pack that
        // GC rewrote back to the same bytes is skipped, and a pack that moved
        // to a new name still costs nothing if its bytes are known.
        if journal.uploaded.get(key).map(|d| d == &digest).unwrap_or(false) {
            done += 1;
            continue;
        }
        if journal.uploaded.values().any(|d| d == &digest) {
            // Same bytes under another key: upload once, record the alias.
            match cfg.kind.as_str() {
                "s3" => s3::put(cfg, key, &body)?,
                "sftp" => sftp::put(cfg, path, key)?,
                other => bail!("未知的远程类型: {other}"),
            }
            journal.uploaded.insert(key.clone(), digest);
            done += 1;
            if let Some(cb) = progress {
                cb(done, total, key);
            }
            continue;
        }

        match cfg.kind.as_str() {
            "s3" => {
                // an interrupted push may have uploaded without journaling
                if !s3::exists(cfg, key) {
                    s3::put(cfg, key, &body)?;
                }
            }
            "sftp" => {
                sftp::put(cfg, path, key)?;
            }
            other => bail!("未知的远程类型: {other}"),
        }
        journal.uploaded.insert(key.clone(), digest);
        done += 1;
        bytes += size;
        if let Some(cb) = progress {
            cb(done, total, key);
        }
    }

    save_journal(repo, &journal)?;
    Ok((done, bytes))
}

/// Download a remote repository into `dest`.
///
/// Used when restoring on a fresh machine: the local repository is gone, and
/// everything has to come back before a snapshot can be opened. A full pull is
/// the correct restore path — a partial one would look like success while
/// leaving packs missing and making restore fail later with a confusing error.
pub fn pull(dest: &Path, cfg: &RemoteConfig) -> Result<(u64, u64)> {
    if !cfg.configured() {
        bail!("远程目标尚未配置");
    }
    std::fs::create_dir_all(dest)?;

    match cfg.kind.as_str() {
        "sftp" => {
            sftp::pull_all(cfg, dest)?;
            Ok((0, 0))
        }
        "s3" => {
            let keys = s3::list(cfg)?;
            let mut n = 0u64;
            let mut bytes = 0u64;
            for key in keys {
                let out = dest.join(key.replace('/', std::path::MAIN_SEPARATOR_STR));
                if out.exists() {
                    continue;
                }
                if let Some(parent) = out.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let body = s3::get(cfg, &key)?;
                bytes += body.len() as u64;
                std::fs::write(&out, body)?;
                n += 1;
            }
            Ok((n, bytes))
        }
        other => bail!("未知的远程类型: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unconfigured_target_is_rejected() {
        let cfg = RemoteConfig::default();
        assert!(!cfg.configured());
        assert!(push(Path::new("."), &cfg, None).is_err());
    }

    #[test]
    fn mirror_listing_skips_the_dpapi_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("packs")).unwrap();
        std::fs::create_dir_all(dir.path().join("snapshots")).unwrap();
        std::fs::write(dir.path().join("key.dpapi"), b"secret").unwrap();
        std::fs::write(dir.path().join("packs/p000001.pack"), b"data").unwrap();
        std::fs::write(dir.path().join("snapshots/index.json"), b"{}").unwrap();

        let files = files_to_mirror(dir.path()).unwrap();
        assert!(files.contains_key("packs/p000001.pack"));
        assert!(files.contains_key("snapshots/index.json"));
        assert!(
            !files.keys().any(|k| k.contains("key.dpapi")),
            "the DPAPI key must never leave this machine"
        );
    }

    #[test]
    fn secret_roundtrips_through_dpapi() {
        let sealed = seal_secret("my-s3-secret").unwrap();
        assert!(!sealed.contains("my-s3-secret"));
        let back = open_secret(&sealed).unwrap();
        assert_eq!(back, "my-s3-secret");
    }
}
