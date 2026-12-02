//! Gateway security: bearer tokens, Host allow-list (DNS-rebinding defence, cf. Ollama
//! CVE-2024-28224) and Origin allow-list.

use anyhow::{Context, Result};
use std::io::Read;
use std::path::Path;
use subtle::ConstantTimeEq;

/// 256-bit random token, hex encoded, from the OS CSPRNG.
pub fn random_hex(n_bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; n_bytes];
    std::fs::File::open("/dev/urandom")
        .context("open /dev/urandom")?
        .read_exact(&mut buf)
        .context("read /dev/urandom")?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Load the admin token, creating it (mode 0600) on first run.
/// TODO(Phase 3): mirror into the macOS Keychain for the SwiftUI client.
pub fn load_or_create_token(path: &Path) -> Result<String> {
    if path.exists() {
        let t = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let t = t.trim().to_string();
        if t.len() >= 32 {
            return Ok(t);
        }
    }
    let t = format!("aether-{}", random_hex(32)?);
    crate::paths::write_private(path, t.as_bytes())?;
    Ok(t)
}

/// Extract a client credential from `Authorization: Bearer …` or `x-api-key: …`
/// (Anthropic-style clients such as Claude Code may use either).
pub fn extract_token(headers: &axum::http::HeaderMap) -> Option<&str> {
    if let Some(v) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let v = v.trim();
        if let Some(rest) = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")) {
            return Some(rest.trim());
        }
    }
    headers.get("x-api-key").and_then(|v| v.to_str().ok()).map(str::trim)
}

pub fn token_matches(presented: &str, expected: &str) -> bool {
    presented.len() == expected.len() && bool::from(presented.as_bytes().ct_eq(expected.as_bytes()))
}

/// Accept only loopback Host values for our own port. A DNS-rebinding page sends
/// `Host: attacker.example:<port>`, which is rejected here.
pub fn host_allowed(host: &str, port: u16) -> bool {
    let host = host.trim().to_ascii_lowercase();
    [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ]
    .contains(&host)
}

/// Browsers attach Origin to cross-origin requests. Only our own loopback origins are allowed;
/// non-browser clients (curl, SDKs, agents) usually send no Origin, which is fine.
/// The only browser origins allowed to talk to the gateway (and, via `--cors-origins`, to the
/// engine and its router children).
pub fn loopback_origins(port: u16) -> [String; 3] {
    [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ]
}

pub fn origin_allowed(origin: &str, port: u16) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    loopback_origins(port).contains(&o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_checks() {
        assert!(host_allowed("127.0.0.1:47615", 47615));
        assert!(host_allowed("LOCALHOST:47615", 47615));
        assert!(host_allowed("[::1]:47615", 47615));
        assert!(!host_allowed("127.0.0.1", 47615));
        assert!(!host_allowed("evil.example:47615", 47615));
        assert!(!host_allowed("127.0.0.1:1", 47615));
    }

    #[test]
    fn origin_checks() {
        assert!(origin_allowed("http://localhost:47615", 47615));
        assert!(!origin_allowed("https://evil.example", 47615));
        assert!(!origin_allowed("null", 47615));
    }

    #[test]
    fn token_compare() {
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abc", "abd"));
        assert!(!token_matches("ab", "abc"));
    }

    #[test]
    fn token_file_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("token");
        let a = load_or_create_token(&p).unwrap();
        let b = load_or_create_token(&p).unwrap();
        assert_eq!(a, b);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
