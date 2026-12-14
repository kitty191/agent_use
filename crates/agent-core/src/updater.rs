//! Item 50: Opt-in update checker, FIPS 180-4 SHA-256 package verifier,
//! and mandatory pre-upgrade database backup / rollback safeguard.
//! Never fabricates update URLs, release manifests, or signing keys.

use crate::analytics::create_consistent_backup;
use crate::store::Store;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseArtifact {
    pub platform: String, // e.g. "macos-arm64", "macos-x64", "windows-x64", "linux-x64"
    pub url: String,
    pub sha256: String,
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub build_number: Option<u64>,
    pub published_at: String,
    pub notes: String,
    pub min_schema_version: Option<i32>,
    pub artifacts: Vec<ReleaseArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateEvaluation {
    pub current_version: String,
    pub latest_version: String,
    pub build_number: Option<u64>,
    pub update_available: bool,
    pub notes: String,
    pub artifact: Option<ReleaseArtifact>,
    pub configured: bool,
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = clean.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(c), Some(n)) => n > c,
        _ => false,
    }
}

pub fn current_platform_key() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "macos-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "macos-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x64"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        "unknown"
    }
}

pub fn evaluate_manifest(
    current_version: &str,
    platform_key: &str,
    manifest: &UpdateManifest,
) -> Result<UpdateEvaluation> {
    ensure!(
        parse_semver(&manifest.version).is_some(),
        "更新清单版本号无效: {}",
        manifest.version
    );
    let update_available = is_newer_version(current_version, &manifest.version);
    let artifact = manifest
        .artifacts
        .iter()
        .find(|a| a.platform == platform_key)
        .cloned();
    Ok(UpdateEvaluation {
        current_version: current_version.into(),
        latest_version: manifest.version.clone(),
        build_number: manifest.build_number,
        update_available,
        notes: manifest.notes.clone(),
        artifact,
        configured: true,
    })
}

/// Pure-Rust streaming FIPS 180-4 SHA-256 hasher (zero external crate dependencies).
pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn compress(h: &mut [u32; 8], chunk: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *dst = dst.wrapping_add(add);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.h, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.h, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.update(&[0x80]);
        if self.buf_len > 56 {
            let pad = [0u8; 64];
            let n = 64 - self.buf_len;
            self.update(&pad[..n]);
        }
        let pad = [0u8; 56];
        let n = 56 - self.buf_len;
        if n > 0 {
            self.update(&pad[..n]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut hex = String::with_capacity(64);
        for word in self.h {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{word:08x}");
        }
        hex
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 digest (hex lowercase) so package integrity verification
/// requires zero extra crate dependencies.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

pub fn verify_package_sha256(file_path: &Path, expected_sha256: &str) -> Result<()> {
    let bytes = std::fs::read(file_path)
        .with_context(|| format!("读取待校验安装包失败: {}", file_path.display()))?;
    let actual = sha256_hex(&bytes);
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || actual != expected {
        bail!("安装包 SHA-256 校验失败（期望 {expected}，实际 {actual}），已拒绝安装");
    }
    Ok(())
}

/// Mandatory pre-upgrade safeguard: verifies package digest AND creates a consistent WAL-safe
/// SQLite backup before any upgrade migration can run.
pub fn prepare_verified_upgrade(
    store: &Store,
    package_path: &Path,
    expected_sha256: &str,
    backup_dir: &Path,
    target_version: &str,
) -> Result<PathBuf> {
    verify_package_sha256(package_path, expected_sha256)?;
    let ts = chrono::Utc::now().timestamp();
    let safe_ver = target_version.replace(|c: char| !c.is_ascii_alphanumeric() && c != '.', "_");
    let backup = backup_dir.join(format!("pre_upgrade_to_{safe_ver}_{ts}.sqlite"));
    create_consistent_backup(store, &backup)?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn phase8_updater_semver_sha256_rejection_and_pre_upgrade_backup() -> Result<()> {
        // FIPS 180-4 test vector for "abc"
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(is_newer_version("0.2.1", "0.3.0"));
        assert!(!is_newer_version("0.2.1", "0.2.1"));
        assert!(!is_newer_version("0.3.0", "0.2.9"));

        let dir = tempdir()?;
        let store = Store::open(&dir.path().join("u.sqlite"))?;
        let pkg = dir.path().join("AgentUse.dmg");
        std::fs::write(&pkg, b"synthetic-installer-bytes")?;
        let good_sha = sha256_hex(b"synthetic-installer-bytes");

        // Tampered digest MUST be rejected before creating backup or installing
        let bad = prepare_verified_upgrade(&store, &pkg, "0000000000000000000000000000000000000000000000000000000000000000", &dir.path().join("bk"), "0.3.0");
        assert!(bad.is_err());

        // Valid digest creates pre-upgrade consistent backup cleanly
        let backup = prepare_verified_upgrade(&store, &pkg, &good_sha, &dir.path().join("bk"), "0.3.0")?;
        assert!(backup.is_file());

        let manifest = UpdateManifest {
            version: "0.3.0".into(),
            build_number: Some(42),
            published_at: "2026-12-13T00:00:00Z".into(),
            notes: "统计修复与性能优化".into(),
            min_schema_version: Some(9),
            artifacts: vec![ReleaseArtifact {
                platform: "macos-arm64".into(),
                url: "https://example.invalid/AgentUse_0.3.0_arm64.dmg".into(),
                sha256: good_sha,
                signature: None,
            }],
        };
        let eval = evaluate_manifest("0.2.1", "macos-arm64", &manifest)?;
        assert!(eval.update_available);
        assert_eq!(eval.build_number, Some(42));
        assert!(eval.artifact.is_some());
        Ok(())
    }
}
