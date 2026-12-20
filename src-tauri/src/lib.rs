use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use tauri::{Manager, Url};
use tokio::sync::OnceCell;

static CLIENT: OnceCell<bypass_core::BypassClient> = OnceCell::const_new();

const ALLOWED_HEADERS: &[&str] = &[
    "accept",
    "accept-language",
    "origin",
    "range",
    "referer",
    "sec-fetch-dest",
    "sec-fetch-mode",
    "sec-fetch-site",
    "user-agent",
];

fn is_valid_dns_hostname(hostname: &str) -> bool {
    if hostname.is_empty() || hostname.len() > 253 {
        return false;
    }
    hostname.split('.').all(|label| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 63
            && bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
    })
}

fn is_allowed_bypass_host(host: &str) -> bool {
    if host == "hitomi.la" || host == "tagindex.hitomi.la" {
        return true;
    }
    let Some(sub) = host.strip_suffix(".gold-usergeneratedcontent.net") else {
        return false;
    };
    !sub.is_empty() && is_valid_dns_hostname(host)
}

fn validate_bypass_url(raw_url: &str) -> Result<(), String> {
    let parsed = Url::parse(raw_url).map_err(|e| format!("Invalid bypass URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("Bypass URL must use HTTPS.".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Bypass URL must not contain user information.".into());
    }
    if parsed.fragment().is_some() {
        return Err("Bypass URL must not contain a fragment.".into());
    }
    if parsed.port_or_known_default() != Some(443) {
        return Err("Bypass URL must use HTTPS port 443.".into());
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| "Bypass URL must contain a host.".to_string())?
        .to_ascii_lowercase();
    if !is_allowed_bypass_host(&host) {
        return Err(format!("Bypass URL host is not allowed: {host}"));
    }
    Ok(())
}

fn has_disallowed_control_char(value: &str) -> bool {
    value
        .bytes()
        .any(|byte| (byte < 0x20 && byte != b'\t') || byte >= 0x7f)
}

fn validate_headers(headers: &Option<HashMap<String, String>>) -> Result<(), String> {
    let Some(headers) = headers else {
        return Ok(());
    };
    if headers.len() > 16 {
        return Err("Too many bypass request headers.".into());
    }

    let mut seen = HashSet::with_capacity(headers.len());
    for (name, value) in headers {
        let lower_name = name.to_ascii_lowercase();
        if !ALLOWED_HEADERS.contains(&lower_name.as_str()) {
            return Err(format!("Bypass request header is not allowed: {name}"));
        }
        if !seen.insert(lower_name.clone()) {
            return Err(format!("Duplicate bypass request header: {name}"));
        }
        if name.len() > 64
            || value.len() > 4096
            || has_disallowed_control_char(name)
            || has_disallowed_control_char(value)
        {
            return Err(format!("Bypass request header is invalid: {name}"));
        }
        if lower_name == "range" && !is_valid_byte_range(value) {
            return Err("Bypass Range header must match bytes=<start>-<end>.".into());
        }
        if lower_name == "origin" && value != "https://hitomi.la" {
            return Err("Bypass Origin header must be https://hitomi.la.".into());
        }
        if lower_name == "referer" && value != "https://hitomi.la/" {
            return Err("Bypass Referer header must be https://hitomi.la/.".into());
        }
    }
    Ok(())
}

fn is_valid_byte_range(value: &str) -> bool {
    let Some(range) = value.strip_prefix("bytes=") else {
        return false;
    };
    let Some((start, end)) = range.split_once('-') else {
        return false;
    };
    !start.is_empty()
        && !end.is_empty()
        && start.bytes().all(|byte| byte.is_ascii_digit())
        && end.bytes().all(|byte| byte.is_ascii_digit())
        && start
            .parse::<u64>()
            .ok()
            .zip(end.parse::<u64>().ok())
            .is_some_and(|(start, end)| start <= end)
}

fn validate_cache_key(cache_key: &str) -> Result<(), String> {
    if cache_key.is_empty() || cache_key.len() > 200 || cache_key == "." || cache_key == ".." {
        return Err("Image cache key is empty, reserved, or too long.".into());
    }
    if !cache_key
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err("Image cache key contains unsupported characters.".into());
    }
    Ok(())
}

fn reject_symlink(path: &Path, label: &str) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("{label} must not be a symlink."));
        }
    }
    Ok(())
}

fn normalize_canonical_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(raw) = path.to_str() {
            if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{unc}"));
            }
            if let Some(drive) = raw.strip_prefix(r"\\?\") {
                return PathBuf::from(drive);
            }
        }
    }
    path
}

fn validate_image_cache_dest(root: &Path, dest: &Path) -> Result<PathBuf, String> {
    if !dest.is_absolute() {
        return Err("Image cache destination must be an absolute path.".into());
    }
    if dest
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("Image cache destination must not contain parent directory traversal.".into());
    }
    reject_symlink(root, "Image cache directory")?;
    let file_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "Image cache destination must include a valid file name.".to_string())?;
    validate_cache_key(file_name)?;
    let parent = dest
        .parent()
        .ok_or_else(|| "Image cache destination has no parent directory.".to_string())?;
    let canonical_root = normalize_canonical_path(
        std::fs::canonicalize(root)
            .map_err(|e| format!("Failed to resolve image cache directory: {e}"))?,
    );
    let canonical_parent = normalize_canonical_path(
        std::fs::canonicalize(parent)
            .map_err(|e| format!("Failed to resolve image cache destination directory: {e}"))?,
    );
    if canonical_parent != canonical_root {
        return Err("Image cache destination must stay inside the image-cache directory.".into());
    }
    let resolved = canonical_root.join(file_name);
    reject_symlink(&resolved, "Image cache destination")?;
    Ok(resolved)
}

async fn get_client() -> Result<&'static bypass_core::BypassClient, String> {
    CLIENT
        .get_or_try_init(|| async {
            bypass_core::BypassClient::new()
                .await
                .map_err(|e| format!("Failed to init bypass client: {e}"))
        })
        .await
}

#[tauri::command]
async fn bypass_fetch(
    url: String,
    headers: Option<HashMap<String, String>>,
) -> Result<serde_json::Value, String> {
    validate_bypass_url(&url)?;
    validate_headers(&headers)?;
    let client = get_client().await?;
    let resp = client
        .fetch(&url, headers)
        .await
        .map_err(|e| format!("Bypass fetch failed: {e}"))?;

    use base64::Engine;
    let body_b64 = base64::engine::general_purpose::STANDARD.encode(&resp.body);

    Ok(serde_json::json!({
        "status": resp.status,
        "headers": resp.headers,
        "body": body_b64
    }))
}

/// Stream a URL's body straight to `dest_path` (one chunk at a time, bounded
/// memory) for the persistent image cache. Returns total bytes written. The JS
/// adapter then serves the file via `convertFileSrc`, so big images never pass
/// through the JS heap.
#[tauri::command]
async fn bypass_download_to_file(
    app: tauri::AppHandle,
    url: String,
    headers: Option<HashMap<String, String>>,
    dest_path: String,
) -> Result<u64, String> {
    validate_bypass_url(&url)?;
    validate_headers(&headers)?;
    let cache_root = app
        .path()
        .app_cache_dir()
        .map_err(|e| format!("Failed to resolve the app cache directory: {e}"))?
        .join("image-cache");
    reject_symlink(&cache_root, "Image cache directory")?;
    std::fs::create_dir_all(&cache_root)
        .map_err(|e| format!("Failed to create image cache directory: {e}"))?;
    let validated_dest = validate_image_cache_dest(&cache_root, Path::new(&dest_path))?;
    let validated_dest_str = validated_dest
        .to_str()
        .ok_or_else(|| "Image cache destination path must be valid UTF-8.".to_string())?;
    let client = get_client().await?;
    client
        .download_to_file(&url, headers, validated_dest_str)
        .await
        .map_err(|e| format!("Bypass download failed: {e}"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_sql::Builder::new().build())
        // Auto-update from GitHub Releases. Endpoint + pubkey live in
        // tauri.conf.json's plugins.updater block. Signature verification
        // is enforced by the plugin against the embedded pubkey.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            bypass_fetch,
            bypass_download_to_file
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::{
        is_valid_byte_range, validate_bypass_url, validate_cache_key, validate_headers,
        validate_image_cache_dest,
    };
    use std::collections::HashMap;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn bypass_url_allows_only_approved_https_hosts() {
        for url in [
            "https://hitomi.la/galleries/1.html",
            "https://tagindex.hitomi.la/global/t/e.json",
            "https://ltn.gold-usergeneratedcontent.net/gg.js",
            "https://w1.gold-usergeneratedcontent.net/123/abc.webp",
        ] {
            assert!(validate_bypass_url(url).is_ok(), "expected allowed: {url}");
        }

        for url in [
            "http://hitomi.la/",
            "https://localhost/",
            "https://169.254.169.254/latest/meta-data/",
            "https://gold-usergeneratedcontent.net/",
            "https://.gold-usergeneratedcontent.net/",
            "https://a..gold-usergeneratedcontent.net/",
            "https://.a.gold-usergeneratedcontent.net/",
            "https://-bad.gold-usergeneratedcontent.net/",
            "https://bad-.gold-usergeneratedcontent.net/",
            "https://a_b.gold-usergeneratedcontent.net/",
            "https://evilgold-usergeneratedcontent.net/",
            "https://gold-usergeneratedcontent.net.evil.example/",
            "https://user@hitomi.la/",
            "https://hitomi.la:8443/",
            "https://hitomi.la/#frag",
        ] {
            assert!(
                validate_bypass_url(url).is_err(),
                "expected rejected: {url}"
            );
        }
    }

    #[test]
    fn headers_enforce_allowlist_control_chars_and_ranges() {
        let valid = HashMap::from([
            ("Range".to_string(), "bytes=0-10".to_string()),
            ("Origin".to_string(), "https://hitomi.la".to_string()),
            ("Referer".to_string(), "https://hitomi.la/".to_string()),
        ]);
        assert!(validate_headers(&Some(valid)).is_ok());

        for (name, value) in [
            ("Range", "bytes=0-"),
            ("Range", "bytes=20-10"),
            ("Origin", "https://evil.example"),
            ("X-Test", "ok\r\nInjected: yes"),
            ("User-Agent", "ok\0nul"),
            ("Accept", "ok\x07bell"),
            ("Accept", "ok\u{0080}high"),
        ] {
            let headers = HashMap::from([(name.to_string(), value.to_string())]);
            assert!(validate_headers(&Some(headers)).is_err());
        }
        let duplicate = HashMap::from([
            ("Range".to_string(), "bytes=0-1".to_string()),
            ("range".to_string(), "bytes=0-1".to_string()),
        ]);
        assert!(validate_headers(&Some(duplicate)).is_err());
        assert!(is_valid_byte_range("bytes=0-0"));
        assert!(!is_valid_byte_range("bytes=0-"));
    }

    #[test]
    fn cache_key_and_destination_stay_inside_image_cache_dir() {
        for key in ["image.webp", "abc_123-9.avif", "sha256.deadbeef"] {
            assert!(validate_cache_key(key).is_ok());
        }
        for key in ["", ".", "..", "../image.webp", "a/b.webp", "a\\b.webp"] {
            assert!(validate_cache_key(key).is_err());
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("hipago-cache-test-{nanos}"));
        let root = base.join("image-cache");
        let outside = base.join("other");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let ok = validate_image_cache_dest(&root, &root.join("abc_1.webp"));
        assert!(ok.is_ok());
        assert!(validate_image_cache_dest(&root, &outside.join("abc_1.webp")).is_err());
        assert!(validate_image_cache_dest(&root, &root.join("..").join("abc_1.webp")).is_err());

        let _ = fs::remove_dir_all(&base);
    }
}
