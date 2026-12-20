//! ISP bypass library for HiPaGo.
//!
//! Combines three bypass techniques:
//! 1. **DoH** (DNS over HTTPS) — resolves via Cloudflare 1.1.1.1 to bypass DNS poisoning
//! 2. **TLS ClientHello fragmentation** — splits first TLS packet to defeat SNI-based DPI
//! 3. **ECH when available** — applies HTTPS/SVCB ECHConfigList through rustls
//! 4. **Chrome TLS fingerprint fallback** — uses rquest for hosts without ECHConfigList

pub mod client;
pub mod doh;
mod ech_http;
pub mod proxy;

pub use client::StreamingResponse;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

pub(crate) const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_DOWNLOAD_BYTES: u64 = 128 * 1024 * 1024;

static PART_COUNTER: AtomicU64 = AtomicU64::new(0);

fn is_globally_routable_ipv4(v4: Ipv4Addr) -> bool {
    if v4.is_unspecified()
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_multicast()
    {
        return false;
    }
    let octets = v4.octets();
    // 0.0.0.0/8 ("this network")
    if octets[0] == 0 {
        return false;
    }
    // 100.64.0.0/10 (Shared Address Space / CGNAT)
    if octets[0] == 100 && (octets[1] & 0xc0) == 64 {
        return false;
    }
    // 192.0.0.0/24 (IETF Protocol Assignments)
    if octets[0] == 192 && octets[1] == 0 && octets[2] == 0 {
        return false;
    }
    // 198.18.0.0/15 (Benchmarking)
    if octets[0] == 198 && (octets[1] & 0xfe) == 18 {
        return false;
    }
    // 240.0.0.0/4 (Reserved for future use)
    if octets[0] >= 240 {
        return false;
    }
    true
}

pub(crate) fn is_globally_routable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_globally_routable_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_globally_routable_ipv4(v4);
            }
            if v6.is_unspecified() || v6.is_loopback() || v6.is_multicast() {
                return false;
            }
            let segments = v6.segments();
            // Deprecated IPv4-compatible IPv6 ::/96
            if segments[..6] == [0, 0, 0, 0, 0, 0] {
                return false;
            }
            // Unique Local Addresses fc00::/7
            if (segments[0] & 0xfe00) == 0xfc00 {
                return false;
            }
            // Link-local unicast fe80::/10
            if (segments[0] & 0xffc0) == 0xfe80 {
                return false;
            }
            // Deprecated site-local fec0::/10
            if (segments[0] & 0xffc0) == 0xfec0 {
                return false;
            }
            // Documentation 2001:db8::/32
            if segments[0] == 0x2001 && segments[1] == 0x0db8 {
                return false;
            }
            true
        }
    }
}

pub(crate) fn is_valid_dns_hostname(hostname: &str) -> bool {
    if hostname.is_empty() || hostname.len() > 253 {
        return false;
    }
    if hostname.parse::<IpAddr>().is_ok() {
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

pub(crate) fn create_unique_part_path(dest_path: &str) -> String {
    let seq = PART_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{dest_path}.{}-{seq}.part", std::process::id())
}

#[derive(Debug, Error)]
pub enum BypassError {
    #[error("DoH resolution failed: {0}")]
    DohError(String),

    #[error("Proxy error: {0}")]
    ProxyError(String),

    #[error("HTTP request failed: {0}")]
    HttpError(String),

    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BypassResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// High-level bypass client combining DoH + SOCKS5 proxy + ECH-capable HTTPS.
///
/// Usage:
/// ```no_run
/// # async fn example() -> Result<(), bypass_core::BypassError> {
/// let client = bypass_core::BypassClient::new().await?;
/// let resp = client.fetch("https://hitomi.la/", None).await?;
/// println!("Status: {}", resp.status);
/// client.shutdown().await;
/// # Ok(())
/// # }
/// ```
pub struct BypassClient {
    inner: client::Client,
    proxy_handle: proxy::ProxyHandle,
}

impl BypassClient {
    /// Create a new bypass client. Starts the in-process SOCKS5 proxy.
    pub async fn new() -> Result<Self, BypassError> {
        let proxy_handle = proxy::start_proxy().await?;
        let inner = client::Client::new(
            proxy_handle.port(),
            proxy_handle.username(),
            proxy_handle.password(),
        )?;
        Ok(Self {
            inner,
            proxy_handle,
        })
    }

    /// Fetch a URL through the bypass pipeline (DoH + fragmentation + Chrome fingerprint).
    pub async fn fetch(
        &self,
        url: &str,
        headers: Option<HashMap<String, String>>,
    ) -> Result<BypassResponse, BypassError> {
        self.inner.fetch(url, headers).await
    }

    /// Fetch with streaming body — headers/status return immediately,
    /// body chunks arrive via the mpsc receiver. Memory usage = 1 chunk at a time.
    pub async fn fetch_streaming(
        &self,
        url: &str,
        headers: Option<HashMap<String, String>>,
    ) -> Result<StreamingResponse, BypassError> {
        self.inner.fetch_streaming(url, headers).await
    }

    /// Stream a URL's body straight to `dest_path` (one chunk at a time, bounded
    /// memory). Returns total bytes written. Used by the persistent image cache so
    /// big images are never materialised in memory.
    pub async fn download_to_file(
        &self,
        url: &str,
        headers: Option<HashMap<String, String>>,
        dest_path: &str,
    ) -> Result<u64, BypassError> {
        self.inner.download_to_file(url, headers, dest_path).await
    }

    /// Shut down the SOCKS5 proxy.
    pub async fn shutdown(&self) {
        self.proxy_handle.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::{is_globally_routable_ip, is_valid_dns_hostname};
    use std::net::IpAddr;

    #[test]
    fn classifies_globally_routable_and_non_public_ips() {
        for allowed in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(
                is_globally_routable_ip(ip),
                "expected routable IP: {allowed}"
            );
        }

        for blocked in [
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.254",
            "192.0.0.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "fec0::1",
            "2001:db8::1",
            "ff02::1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(
                !is_globally_routable_ip(ip),
                "expected non-public IP blocked: {blocked}"
            );
        }
    }

    #[test]
    fn validates_dns_hostnames_strictly() {
        for valid in [
            "hitomi.la",
            "tagindex.hitomi.la",
            "ltn.gold-usergeneratedcontent.net",
            "a1-b2.example",
        ] {
            assert!(is_valid_dns_hostname(valid), "expected valid host: {valid}");
        }

        let long_host = format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(63)
        );
        for invalid in [
            "",
            ".example.com",
            "example.com.",
            "a..b.com",
            "-bad.example.com",
            "bad-.example.com",
            "a&type=TXT",
            "a?b",
            "a/b",
            "127.0.0.1",
            long_host.as_str(),
        ] {
            assert!(
                !is_valid_dns_hostname(invalid),
                "expected invalid host rejected: {invalid}"
            );
        }
    }
}
