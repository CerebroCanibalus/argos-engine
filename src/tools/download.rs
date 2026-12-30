use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use flojo_mcp::prelude::*;
use flojo_mcp::serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::config::Config;
use crate::error::ArgosError;

const MAX_FILENAME_CHARS: usize = 180;
const CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Serialize, Clone, Debug)]
pub struct DownloadOutcome {
    pub url: String,
    pub final_url: String,
    pub path: String,
    pub filename: String,
    pub bytes: u64,
    pub sha256: String,
    pub content_type: Option<String>,
}

/// Whether an IP is private/loopback/link-local and must never be fetched.
fn blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_documentation()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xC0) == 64) // CGNAT 100.64.0.0/10
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
}

fn blocked_hostname(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower == "metadata"
}

async fn ensure_public_url(url: &Url) -> Result<(), String> {
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(format!(
            "only http/https URLs are allowed (got scheme {:?})",
            url.scheme()
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with embedded credentials are not allowed".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "URL has no host".to_string())?
        .to_string();
    if blocked_hostname(&host) {
        return Err(format!("host {host:?} is local and blocked"));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if blocked_ip(ip) {
            return Err(format!("address {ip} is private/local and blocked"));
        }
        return Ok(());
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let addrs = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|ex| format!("cannot resolve {host}: {ex}"))?;
    let mut any = false;
    for addr in addrs {
        any = true;
        if blocked_ip(addr.ip()) {
            return Err(format!(
                "host {host} resolves to private/local address {}",
                addr.ip()
            ));
        }
    }
    if !any {
        return Err(format!("host {host} did not resolve"));
    }
    Ok(())
}

/// Turn arbitrary text into a safe single-component filename.
fn sanitize_filename(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut cleaned: String = last
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "download".into();
    }
    if cleaned.chars().count() > MAX_FILENAME_CHARS {
        let ext = Path::new(&cleaned)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let keep = MAX_FILENAME_CHARS.saturating_sub(ext.chars().count());
        let stem: String = cleaned.chars().take(keep).collect();
        cleaned = format!("{stem}{ext}");
    }
    cleaned
}

/// Validate an optional subdirectory path relative to the download root.
fn safe_subdir_parts(raw: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    for piece in raw.split(['/', '\\']) {
        let piece = piece.trim();
        if piece.is_empty() || piece == "." {
            continue;
        }
        if piece == ".." {
            return Err("directory may not contain '..'".into());
        }
        if piece.chars().any(|c| c.is_control()) {
            return Err("directory contains control characters".into());
        }
        parts.push(sanitize_filename(piece));
    }
    Ok(parts)
}

fn content_disposition_filename(value: &str) -> Option<String> {
    for part in value.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename*=") {
            let decoded = rest
                .split_once("''")
                .map(|(_, value)| value)
                .unwrap_or(rest)
                .trim_matches('"');
            let decoded = urlencoding_decode(decoded);
            if !decoded.is_empty() {
                return Some(decoded);
            }
        } else if let Some(rest) = part.strip_prefix("filename=") {
            let value = rest.trim().trim_matches('"');
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn urlencoding_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn derive_filename(url: &Url, content_disposition: Option<&str>) -> String {
    if let Some(disposition) = content_disposition
        && let Some(name) = content_disposition_filename(disposition)
    {
        return sanitize_filename(&name);
    }
    let path = url.path();
    let segment = path.rsplit('/').find(|s| !s.is_empty() && *s != "/");
    match segment {
        Some(segment) if !segment.is_empty() && segment != "/" => sanitize_filename(segment),
        _ => "download".into(),
    }
}

fn download_root(config: &Config) -> PathBuf {
    if let Some(dir) = &config.download_dir {
        return dir.clone();
    }
    #[cfg(windows)]
    {
        if let Ok(profile) = std::env::var("USERPROFILE")
            && !profile.trim().is_empty()
        {
            return PathBuf::from(profile)
                .join("Downloads")
                .join("argos-engine");
        }
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join("Downloads").join("argos-engine");
    }
    std::env::temp_dir().join("argos-engine-downloads")
}

fn resolve_target(
    root: &Path,
    directory: Option<&str>,
    filename: &str,
    overwrite: bool,
) -> Result<PathBuf, String> {
    let mut base = root.to_path_buf();
    if let Some(dir) = directory {
        for part in safe_subdir_parts(dir)? {
            base.push(part);
        }
    }
    std::fs::create_dir_all(&base)
        .map_err(|ex| format!("cannot create directory {}: {ex}", base.display()))?;
    let canonical_root = root
        .canonicalize()
        .map_err(|ex| format!("cannot resolve root {}: {ex}", root.display()))?;
    let canonical_base = base
        .canonicalize()
        .map_err(|ex| format!("cannot resolve directory {}: {ex}", base.display()))?;
    if !canonical_base.starts_with(&canonical_root) {
        return Err("target directory escapes the download root".into());
    }
    let target = canonical_base.join(filename);
    if target.exists() && !overwrite {
        return Err(format!(
            "{} already exists; pass overwrite=true to replace it",
            target.display()
        ));
    }
    Ok(target)
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[tool(
    description = "Download a file from an http(s) URL to local disk and return its path + integrity metadata. Use it after `search`/`research` picks a concrete artifact URL (mod, archive, PDF, image, dataset...). Saves under `ARGOS_DOWNLOAD_DIR` (default: <Downloads>/argos-engine). `filename` overrides the derived name; `directory` is a safe subfolder under the root; `overwrite=true` replaces an existing file; `expected_sha256` verifies the checksum before keeping the file; `max_bytes` caps the download (never above ARGOS_DOWNLOAD_MAX_BYTES, default 100 MiB). Safety: http(s) only, SSRF guard blocks localhost/private/link-local hosts (including redirects), streaming size cap, 30s idle timeout, filename sanitization and strict containment inside the download root. Returns {url, final_url, path, filename, bytes, sha256, content_type}.",
    read_only_hint = false,
    destructive_hint = false,
    idempotent_hint = false,
    open_world_hint = true
)]
pub async fn download(
    url: String,
    filename: Option<String>,
    directory: Option<String>,
    max_bytes: Option<u64>,
    expected_sha256: Option<String>,
    overwrite: Option<bool>,
) -> Result<DownloadOutcome, ToolError> {
    let url = url.trim().to_string();
    if url.is_empty() {
        return Err(ArgosError::InvalidQuery("url must not be empty".into()).into());
    }
    let parsed =
        Url::parse(&url).map_err(|ex| ArgosError::Download(format!("invalid url: {ex}")))?;
    ensure_public_url(&parsed)
        .await
        .map_err(ArgosError::Download)?;

    let config = Config::from_env();
    let cap = config.download_max_bytes.max(1024);
    let limit = max_bytes.unwrap_or(cap).clamp(1, cap);
    let overwrite = overwrite.unwrap_or(false);
    let expected_sha256 = expected_sha256
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(expected) = &expected_sha256
        && (expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(ArgosError::Download(
            "expected_sha256 must be a 64-character hex string".into(),
        )
        .into());
    }

    let client = reqwest::Client::builder()
        .user_agent(concat!("argos-engine/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many redirects");
            }
            let next = attempt.url();
            if next.scheme() != "http" && next.scheme() != "https" {
                return attempt.error("redirect to non-http scheme blocked");
            }
            if let Some(host) = next.host_str() {
                if blocked_hostname(host) {
                    return attempt.error("redirect to local host blocked");
                }
                if let Ok(ip) = host.parse::<IpAddr>()
                    && blocked_ip(ip)
                {
                    return attempt.error("redirect to private address blocked");
                }
            }
            attempt.follow()
        }))
        .build()
        .map_err(|ex| ArgosError::Download(format!("http client: {ex}")))?;

    let response = client
        .get(parsed.clone())
        .send()
        .await
        .map_err(|ex| ArgosError::Download(format!("request failed: {ex}")))?;

    let final_url = response.url().clone();
    ensure_public_url(&final_url)
        .await
        .map_err(ArgosError::Download)?;

    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        return Err(ArgosError::Download(format!("upstream answered HTTP {code}")).into());
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let declared_len = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    if let Some(len) = declared_len
        && len > limit
    {
        return Err(ArgosError::Download(format!(
            "file is {len} bytes, above the {limit}-byte limit"
        ))
        .into());
    }

    let disposition = response
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let derived = derive_filename(&final_url, disposition.as_deref());
    let filename = match filename {
        Some(custom) if !custom.trim().is_empty() => sanitize_filename(custom.trim()),
        _ => derived,
    };

    let root = download_root(&config);
    std::fs::create_dir_all(&root)
        .map_err(|ex| ArgosError::Download(format!("cannot create {}: {ex}", root.display())))?;
    let target = resolve_target(&root, directory.as_deref(), &filename, overwrite)
        .map_err(ArgosError::Download)?;
    let temp = target.with_file_name(format!(".{filename}.part"));

    let mut file = tokio::fs::File::create(&temp)
        .await
        .map_err(|ex| ArgosError::Download(format!("cannot create temp file: {ex}")))?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut response = response;

    loop {
        let next = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, response.chunk()).await;
        match next {
            Err(_) => {
                let _ = tokio::fs::remove_file(&temp).await;
                return Err(ArgosError::Download("timed out waiting for data".into()).into());
            }
            Ok(Err(ex)) => {
                let _ = tokio::fs::remove_file(&temp).await;
                return Err(ArgosError::Download(format!("transfer failed: {ex}")).into());
            }
            Ok(Ok(None)) => break,
            Ok(Ok(Some(chunk))) => {
                total = total.saturating_add(chunk.len() as u64);
                if total > limit {
                    let _ = file.flush().await;
                    drop(file);
                    let _ = tokio::fs::remove_file(&temp).await;
                    return Err(ArgosError::Download(format!(
                        "download exceeded the {limit}-byte limit"
                    ))
                    .into());
                }
                if let Err(ex) = file.write_all(&chunk).await {
                    let _ = tokio::fs::remove_file(&temp).await;
                    return Err(ArgosError::Download(format!("cannot write file: {ex}")).into());
                }
                hasher.update(&chunk);
            }
        }
    }
    let _ = file.flush().await;
    drop(file);

    let digest = hex(&hasher.finalize());
    if let Some(expected) = &expected_sha256
        && expected != &digest
    {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(ArgosError::Download(format!(
            "sha256 mismatch: expected {expected}, got {digest}"
        ))
        .into());
    }

    if target.exists() && !overwrite {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(ArgosError::Download(format!(
            "{} already exists; pass overwrite=true to replace it",
            target.display()
        ))
        .into());
    }
    tokio::fs::rename(&temp, &target)
        .await
        .map_err(|ex| ArgosError::Download(format!("cannot move file into place: {ex}")))?;

    // `canonicalize` returns a Windows extended-length path (\\?\C:\...);
    // strip the prefix so the returned path is the one users expect.
    let path = target.display().to_string();
    let path = path
        .strip_prefix(r"\\?\")
        .map(str::to_string)
        .unwrap_or(path);
    Ok(DownloadOutcome {
        url,
        final_url: final_url.to_string(),
        path,
        filename,
        bytes: total,
        sha256: digest,
        content_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_private_and_local_addresses() {
        for bad in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.10",
            "172.16.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
        ] {
            assert!(
                blocked_ip(bad.parse().expect("ip literal")),
                "{bad} must be blocked"
            );
        }
        for good in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(
                !blocked_ip(good.parse().expect("ip literal")),
                "{good} must be allowed"
            );
        }
    }

    #[test]
    fn blocks_local_hostnames() {
        for bad in [
            "localhost",
            "foo.localhost",
            "printer.local",
            "x.internal",
            "metadata",
        ] {
            assert!(blocked_hostname(bad), "{bad} must be blocked");
        }
        assert!(!blocked_hostname("example.com"));
    }

    #[test]
    fn sanitizes_filenames_into_single_safe_component() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("C:\\Windows\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_filename("a<b>c:d|e?f*g.txt"), "a_b_c_d_e_f_g.txt");
        assert_eq!(sanitize_filename(".."), "download");
        assert_eq!(sanitize_filename("   "), "download");
        assert_eq!(sanitize_filename("trailing... "), "trailing");
        let long = sanitize_filename(&format!("{}.zip", "x".repeat(400)));
        assert!(long.chars().count() <= MAX_FILENAME_CHARS);
        assert!(long.ends_with(".zip"));
    }

    #[test]
    fn subdir_rejects_traversal_and_stays_relative() {
        assert_eq!(
            safe_subdir_parts("mods/2026").expect("valid"),
            vec!["mods".to_string(), "2026".to_string()]
        );
        assert!(safe_subdir_parts("../escape").is_err());
        assert!(safe_subdir_parts("mods/../../etc").is_err());
        assert_eq!(
            safe_subdir_parts("./").expect("empty ok"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn derives_filename_from_url_and_content_disposition() {
        let url = Url::parse("https://example.com/files/cool%20mod.zip?x=1").expect("url");
        assert_eq!(derive_filename(&url, None), "cool%20mod.zip");
        assert_eq!(
            derive_filename(&url, Some("attachment; filename=\"real-name.zip\"")),
            "real-name.zip"
        );
        assert_eq!(
            derive_filename(&url, Some("attachment; filename*=UTF-8''my%20file.zip")),
            "my file.zip"
        );
        let no_path = Url::parse("https://example.com/").expect("url");
        assert_eq!(derive_filename(&no_path, None), "download");
    }
}
