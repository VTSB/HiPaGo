//! HTTP client with ECH-capable HTTPS and Chrome TLS fallback via rquest.
//!
//! ECH-capable hosts use a direct rustls ECH transport. Other hosts, or ECH
//! attempts that fail before a response is exposed, fall back to the local
//! SOCKS5 proxy path for DoH + fragmentation.

use crate::ech_http::EchHttpClient;
use crate::{BypassError, BypassResponse};
use rquest::Impersonate;
use std::collections::HashMap;
use std::error::Error as StdError;
use std::net::IpAddr;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

/// HTTP client configured with Chrome TLS fingerprint and SOCKS5 proxy.
pub struct Client {
    inner: rquest::Client,
    ech: EchHttpClient,
}

fn validate_request_url(url: &str) -> Result<url::Url, BypassError> {
    let parsed = url::Url::parse(url)
        .map_err(|e| BypassError::HttpError(format!("Invalid request URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(BypassError::HttpError("Request URL must use HTTPS".into()));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BypassError::HttpError(
            "Request URL must not contain user information".into(),
        ));
    }
    match parsed.host() {
        Some(url::Host::Ipv4(ip)) => {
            if !crate::is_globally_routable_ip(IpAddr::V4(ip)) {
                return Err(BypassError::HttpError(format!(
                    "Request URL targets non-public IP: {ip}"
                )));
            }
        }
        Some(url::Host::Ipv6(ip)) => {
            if !crate::is_globally_routable_ip(IpAddr::V6(ip)) {
                return Err(BypassError::HttpError(format!(
                    "Request URL targets non-public IP: {ip}"
                )));
            }
        }
        Some(url::Host::Domain(domain)) => {
            let normalized = crate::doh::normalize_hostname(domain);
            if !crate::is_valid_dns_hostname(&normalized) {
                return Err(BypassError::HttpError(format!(
                    "Request URL has invalid hostname: {domain}"
                )));
            }
        }
        None => {
            return Err(BypassError::HttpError(
                "Request URL must contain a host".into(),
            ));
        }
    }
    Ok(parsed)
}

impl Client {
    /// Create a new client that routes through the local SOCKS5 proxy.
    pub fn new(
        proxy_port: u16,
        proxy_username: &str,
        proxy_password: &str,
    ) -> Result<Self, BypassError> {
        // Use socks5h so rquest passes hostnames to the local proxy. Plain
        // socks5 resolves locally first, bypassing our DoH resolver.
        let proxy = rquest::Proxy::all(format!(
            "socks5h://{proxy_username}:{proxy_password}@127.0.0.1:{proxy_port}"
        ))
        .map_err(|e| BypassError::HttpError(format!("Failed to create proxy: {e}")))?;

        let client = rquest::Client::builder()
            .impersonate(Impersonate::Chrome131)
            .enable_ech_grease(true)
            .proxy(proxy)
            .redirect(rquest::redirect::Policy::custom(|attempt| {
                let same_https_origin = attempt.url().scheme() == "https"
                    && attempt.url().username().is_empty()
                    && attempt.url().password().is_none()
                    && attempt.url().port_or_known_default() == Some(443)
                    && attempt.previous().last().is_some_and(|previous| {
                        previous.scheme() == "https"
                            && previous.port_or_known_default() == Some(443)
                            && previous
                                .host_str()
                                .zip(attempt.url().host_str())
                                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
                    });
                if attempt.previous().len() >= 5 {
                    attempt.error("too many redirects")
                } else if same_https_origin {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| BypassError::HttpError(format!("Failed to build client: {e}")))?;

        Ok(Self {
            inner: client,
            ech: EchHttpClient::new(),
        })
    }

    /// Fetch a URL with bypass (DoH + fragmentation + Chrome fingerprint).
    pub async fn fetch(
        &self,
        url: &str,
        headers: Option<HashMap<String, String>>,
    ) -> Result<BypassResponse, BypassError> {
        validate_request_url(url)?;

        if let Some(response) = self.ech.fetch(url, headers.as_ref()).await? {
            return Ok(response);
        }

        let mut request = self.inner.get(url);

        // Add custom headers
        if let Some(hdrs) = headers {
            for (key, value) in hdrs {
                request = request.header(&key, &value);
            }
        }

        let mut response = request
            .send()
            .await
            .map_err(|e| BypassError::HttpError(format_error_chain("Request failed", &e)))?;

        if response
            .content_length()
            .is_some_and(|len| len > crate::MAX_RESPONSE_BYTES as u64)
        {
            return Err(BypassError::HttpError(format!(
                "Response exceeded {} bytes",
                crate::MAX_RESPONSE_BYTES
            )));
        }

        let status = response.status().as_u16();

        let mut resp_headers = HashMap::new();
        for (key, value) in response.headers() {
            if let Ok(v) = value.to_str() {
                resp_headers.insert(key.to_string(), v.to_string());
            }
        }

        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| BypassError::HttpError(format_error_chain("Failed to read body", &e)))?
        {
            if chunk.len() > crate::MAX_RESPONSE_BYTES.saturating_sub(body.len()) {
                return Err(BypassError::HttpError(format!(
                    "Response exceeded {} bytes",
                    crate::MAX_RESPONSE_BYTES
                )));
            }
            body.extend_from_slice(&chunk);
        }

        Ok(BypassResponse {
            status,
            headers: resp_headers,
            body,
        })
    }

    /// Fetch with streaming body — headers/status return immediately,
    /// body chunks arrive via the mpsc receiver. Memory usage = 1 chunk at a time.
    pub async fn fetch_streaming(
        &self,
        url: &str,
        headers: Option<HashMap<String, String>>,
    ) -> Result<StreamingResponse, BypassError> {
        validate_request_url(url)?;

        if let Some(response) = self.ech.fetch_streaming(url, headers.as_ref()).await? {
            return Ok(response);
        }

        let mut request = self.inner.get(url);
        if let Some(hdrs) = headers {
            for (key, value) in hdrs {
                request = request.header(&key, &value);
            }
        }

        let response = request
            .send()
            .await
            .map_err(|e| BypassError::HttpError(format_error_chain("Request failed", &e)))?;

        let status = response.status().as_u16();
        let mut resp_headers = HashMap::new();
        for (key, value) in response.headers() {
            if let Ok(v) = value.to_str() {
                resp_headers.insert(key.to_string(), v.to_string());
            }
        }

        // Channel with small buffer — provides backpressure
        let (tx, rx) = mpsc::channel::<Vec<u8>>(4);

        tokio::spawn(async move {
            let mut response = response;
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        if tx.send(chunk.to_vec()).await.is_err() {
                            break; // receiver dropped (client disconnected)
                        }
                    }
                    Ok(None) => break, // body complete
                    Err(_) => break,   // read error — signal EOF
                }
            }
            // tx drops here → receiver gets None
        });

        Ok(StreamingResponse {
            status,
            headers: resp_headers,
            body_rx: rx,
        })
    }

    /// Stream a URL's body directly to `dest_path`, one chunk at a time, so the
    /// full payload never lives in memory (used by the image cache so big reader
    /// images are never materialised in the JS heap). Returns total bytes written.
    ///
    /// Writes to a unique `.part` temp file and renames on success, so an
    /// interrupted download never leaves a truncated file that later reads as a
    /// valid cache hit. On a non-2xx response (or read error) the partial file is
    /// removed and an error returned.
    pub async fn download_to_file(
        &self,
        url: &str,
        headers: Option<HashMap<String, String>>,
        dest_path: &str,
    ) -> Result<u64, BypassError> {
        validate_request_url(url)?;

        if let Some(written) = self
            .ech
            .download_to_file(url, headers.as_ref(), dest_path)
            .await?
        {
            return Ok(written);
        }

        let mut request = self.inner.get(url);
        if let Some(hdrs) = headers {
            for (key, value) in hdrs {
                request = request.header(&key, &value);
            }
        }

        let mut response = request
            .send()
            .await
            .map_err(|e| BypassError::HttpError(format_error_chain("Request failed", &e)))?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(BypassError::HttpError(format!(
                "Image fetch failed with HTTP {status}"
            )));
        }

        if response
            .content_length()
            .is_some_and(|len| len > crate::MAX_DOWNLOAD_BYTES)
        {
            return Err(BypassError::HttpError(format!(
                "Download exceeded {} bytes",
                crate::MAX_DOWNLOAD_BYTES
            )));
        }

        if let Some(parent) = std::path::Path::new(dest_path).parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let tmp_path = crate::create_unique_part_path(dest_path);
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .await?;

        let write_result = async {
            let mut total: u64 = 0;
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| BypassError::HttpError(format!("Body read failed: {e}")))?
            {
                let next_total = total
                    .checked_add(chunk.len() as u64)
                    .ok_or_else(|| BypassError::HttpError("Download size overflowed".into()))?;
                if next_total > crate::MAX_DOWNLOAD_BYTES {
                    return Err(BypassError::HttpError(format!(
                        "Download exceeded {} bytes",
                        crate::MAX_DOWNLOAD_BYTES
                    )));
                }
                file.write_all(&chunk).await?;
                total = next_total;
            }
            file.flush().await?;
            Ok::<u64, BypassError>(total)
        }
        .await;

        match write_result {
            Ok(total) => {
                drop(file);
                if let Err(err) = tokio::fs::rename(&tmp_path, dest_path).await {
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    return Err(BypassError::IoError(err));
                }
                Ok(total)
            }
            Err(err) => {
                drop(file);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                Err(err)
            }
        }
    }
}

fn format_error_chain(context: &str, err: &dyn StdError) -> String {
    let mut message = format!("{context}: {err}");
    let mut source = err.source();
    while let Some(err) = source {
        message.push_str(&format!("; caused by: {err}"));
        source = err.source();
    }
    message
}

/// Response with streaming body via channel.
pub struct StreamingResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body_rx: mpsc::Receiver<Vec<u8>>,
}

#[cfg(test)]
mod tests {
    use super::validate_request_url;

    #[test]
    fn validate_request_url_allows_public_https_and_blocks_ssrf_schemes() {
        assert!(validate_request_url("https://hitomi.la/").is_ok());
        assert!(validate_request_url("https://ltn.gold-usergeneratedcontent.net/gg.js").is_ok());

        for bad in [
            "http://hitomi.la/",
            "file:///etc/passwd",
            "https://user:pass@hitomi.la/",
            "https://127.0.0.1/",
            "https://169.254.169.254/latest/meta-data/",
            "https://[::1]/",
            "https://10.0.0.1/",
        ] {
            assert!(
                validate_request_url(bad).is_err(),
                "expected rejected URL: {bad}"
            );
        }
    }
}
