//! In-process SOCKS5 proxy with DoH resolution and TLS ClientHello fragmentation.
//!
//! This lightweight proxy sits between the rquest HTTP client and the target server.
//! It handles:
//! 1. DNS resolution via DoH (bypasses ISP DNS poisoning)
//! 2. TCP connection with nodelay (ensures separate TCP segments)
//! 3. First-write fragmentation (splits TLS ClientHello at byte 5 to defeat SNI-based DPI)

use crate::doh::DohResolver;
use crate::BypassError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

// Split TLS ClientHello at the record header boundary (byte 5).
// Fragment 1 = 5-byte TLS record header (content type, version, length) — too small for DPI to inspect.
// Fragment 2 = rest of ClientHello after delay — DPI reassembly timeout has expired.
// This is more robust than splitting at a fixed SNI offset (~120) which varies by TLS implementation.
// Strategy matches GoodbyeDPI / zapret proven approach.
const FIRST_SPLIT: usize = 5;
const FRAGMENT_DELAY_MS: u64 = 200;
const MAX_FRAGMENTED_HANDSHAKES: usize = 4;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

struct ProxyAuth {
    username: String,
    password: String,
}

fn generate_proxy_auth() -> Result<ProxyAuth, BypassError> {
    use rustls::crypto::aws_lc_rs;
    let mut raw = [0u8; 16];
    aws_lc_rs::default_provider()
        .secure_random
        .fill(&mut raw)
        .map_err(|_| BypassError::ProxyError("Failed to generate SOCKS5 credentials".into()))?;
    let mut password = String::with_capacity(raw.len() * 2);
    for byte in raw {
        password.push_str(&format!("{byte:02x}"));
    }
    Ok(ProxyAuth {
        username: "hipago".to_string(),
        password,
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

enum TargetHost {
    Ip(IpAddr),
    Domain(String),
}

/// Handle to the running SOCKS5 proxy.
pub struct ProxyHandle {
    port: u16,
    username: String,
    password: String,
    shutdown: Arc<Notify>,
}

impl ProxyHandle {
    /// Get the port the proxy is listening on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Get the per-instance SOCKS5 username.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// Get the per-instance SOCKS5 password.
    pub fn password(&self) -> &str {
        &self.password
    }

    /// Signal the proxy to shut down.
    pub async fn shutdown(&self) {
        self.shutdown.notify_waiters();
    }
}

/// Start the in-process SOCKS5 proxy on a random port.
pub async fn start_proxy() -> Result<ProxyHandle, BypassError> {
    let auth = generate_proxy_auth()?;
    let username = auth.username.clone();
    let password = auth.password.clone();
    let auth = Arc::new(auth);

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let shutdown = Arc::new(Notify::new());
    let resolver = DohResolver::new();
    let fragment_slots = Arc::new(Semaphore::new(MAX_FRAGMENTED_HANDSHAKES));

    let shutdown_clone = shutdown.clone();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                accept_result = listener.accept() => {
                    match accept_result {
                        Ok((stream, _)) => {
                            let resolver = resolver.clone();
                            let fragment_slots = fragment_slots.clone();
                            let auth = Arc::clone(&auth);
                            tokio::spawn(handle_client(stream, resolver, fragment_slots, auth));
                        }
                        Err(e) => {
                            eprintln!("[bypass-proxy] accept error: {e}");
                        }
                    }
                }
                _ = shutdown_clone.notified() => {
                    break;
                }
            }
        }
    });

    Ok(ProxyHandle {
        port,
        username,
        password,
        shutdown,
    })
}

/// Handle a single SOCKS5 client connection.
async fn handle_client(
    mut client: TcpStream,
    resolver: DohResolver,
    fragment_slots: Arc<Semaphore>,
    auth: Arc<ProxyAuth>,
) {
    if let Err(e) = handle_client_inner(&mut client, &resolver, fragment_slots, &auth).await {
        eprintln!("[bypass-proxy] connection error: {e}");
    }
}

async fn read_authenticated_connect_target(
    client: &mut TcpStream,
    auth: &ProxyAuth,
) -> Result<(TargetHost, u16), Box<dyn std::error::Error + Send + Sync>> {
    // --- SOCKS5 Greeting ---
    let mut buf = [0u8; 2];
    client.read_exact(&mut buf).await?;

    if buf[0] != 0x05 {
        return Err("Not SOCKS5".into());
    }

    let nmethods = buf[1] as usize;
    let mut methods = vec![0u8; nmethods];
    client.read_exact(&mut methods).await?;

    // Require RFC 1929 username/password authentication (0x02) so other local
    // processes cannot use this loopback SOCKS5 listener unauthenticated.
    if !methods.contains(&0x02) {
        client.write_all(&[0x05, 0xFF]).await?;
        return Err("SOCKS5 username/password authentication required".into());
    }
    client.write_all(&[0x05, 0x02]).await?;

    // --- RFC 1929 Subnegotiation ---
    let mut auth_head = [0u8; 2];
    client.read_exact(&mut auth_head).await?;
    let auth_ver = auth_head[0];
    let ulen = auth_head[1] as usize;
    let mut uname = vec![0u8; ulen];
    client.read_exact(&mut uname).await?;

    let mut plen_buf = [0u8; 1];
    client.read_exact(&mut plen_buf).await?;
    let plen = plen_buf[0] as usize;
    let mut passwd = vec![0u8; plen];
    client.read_exact(&mut passwd).await?;

    let valid_auth = auth_ver == 0x01
        && constant_time_eq(&uname, auth.username.as_bytes())
        && constant_time_eq(&passwd, auth.password.as_bytes());
    if !valid_auth {
        client.write_all(&[0x01, 0x01]).await?;
        return Err("SOCKS5 authentication failed".into());
    }
    client.write_all(&[0x01, 0x00]).await?;

    // --- SOCKS5 Connect Request ---
    // +----+-----+-------+------+----------+----------+
    // |VER | CMD |  RSV  | ATYP | DST.ADDR | DST.PORT |
    // +----+-----+-------+------+----------+----------+
    let mut header = [0u8; 4];
    client.read_exact(&mut header).await?;

    if header[0] != 0x05 || header[1] != 0x01 {
        // Only CONNECT (0x01) is supported
        client
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await?;
        return Err("Only CONNECT command supported".into());
    }

    let atyp = header[3];
    match atyp {
        0x01 => {
            let mut addr = [0u8; 4];
            client.read_exact(&mut addr).await?;
            let mut port_buf = [0u8; 2];
            client.read_exact(&mut port_buf).await?;
            Ok((
                TargetHost::Ip(IpAddr::V4(Ipv4Addr::from(addr))),
                u16::from_be_bytes(port_buf),
            ))
        }
        0x03 => {
            let mut len_buf = [0u8; 1];
            client.read_exact(&mut len_buf).await?;
            let domain_len = len_buf[0] as usize;
            let mut domain = vec![0u8; domain_len];
            client.read_exact(&mut domain).await?;
            let mut port_buf = [0u8; 2];
            client.read_exact(&mut port_buf).await?;
            let hostname = String::from_utf8(domain)?;
            Ok((TargetHost::Domain(hostname), u16::from_be_bytes(port_buf)))
        }
        0x04 => {
            let mut addr = [0u8; 16];
            client.read_exact(&mut addr).await?;
            let mut port_buf = [0u8; 2];
            client.read_exact(&mut port_buf).await?;
            Ok((
                TargetHost::Ip(IpAddr::V6(Ipv6Addr::from(addr))),
                u16::from_be_bytes(port_buf),
            ))
        }
        _ => {
            client
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await?;
            Err(format!("Unsupported address type: {atyp}").into())
        }
    }
}

async fn handle_client_inner(
    client: &mut TcpStream,
    resolver: &DohResolver,
    fragment_slots: Arc<Semaphore>,
    auth: &ProxyAuth,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (target_host, port) = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        read_authenticated_connect_target(client, auth),
    )
    .await
    .map_err(|_| "SOCKS5 handshake timed out")??;

    // --- Resolve DNS via DoH and enforce globally routable IP policy ---
    let (target_label, resolved_ips) = match target_host {
        TargetHost::Ip(ip) => (ip.to_string(), vec![ip]),
        TargetHost::Domain(hostname) => {
            let normalized = crate::doh::normalize_hostname(&hostname);
            if !crate::is_valid_dns_hostname(&normalized) {
                client
                    .write_all(&[0x05, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await?;
                return Err(format!("Invalid SOCKS5 hostname: {hostname}").into());
            }
            let ip_strings = resolver
                .resolve_all(&normalized)
                .await
                .map_err(|e| format!("DoH resolution failed for {normalized}: {e}"))?;
            let mut ips = Vec::with_capacity(ip_strings.len());
            for ip_str in ip_strings {
                let ip = ip_str
                    .parse::<IpAddr>()
                    .map_err(|_| format!("DoH returned invalid IP '{ip_str}' for {normalized}"))?;
                ips.push(ip);
            }
            (normalized, ips)
        }
    };

    for ip in &resolved_ips {
        if !crate::is_globally_routable_ip(*ip) {
            // 0x02 = connection not allowed by ruleset
            client
                .write_all(&[0x05, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await?;
            return Err(format!(
                "Refusing SOCKS5 connection to non-public IP {ip} for {target_label}"
            )
            .into());
        }
    }

    // Gate fragmented TLS handshakes before opening the upstream socket. Waiting
    // here holds only the local SOCKS connection, not a target TCP socket plus
    // relay buffers.
    let fragment_permit = if port == 443 {
        Some(fragment_slots.clone().acquire_owned().await.map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "fragment limiter closed")
        })?)
    } else {
        None
    };

    // --- Connect to target ---
    let mut last_connect_error = None;
    let mut target = None;
    for resolved_ip in &resolved_ips {
        let addr = SocketAddr::new(*resolved_ip, port);
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                target = Some(stream);
                break;
            }
            Ok(Err(e)) => {
                last_connect_error = Some(format!("{addr}: {e}"));
            }
            Err(_) => {
                last_connect_error = Some(format!("{addr}: connect timed out"));
            }
        }
    }
    let mut target = match target {
        Some(stream) => stream,
        None => {
            // Send connection refused reply
            client
                .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await?;
            return Err(format!(
                "Failed to connect to {target_label}:{port}: {}",
                last_connect_error.unwrap_or_else(|| "no addresses attempted".into())
            )
            .into());
        }
    };

    // Set TCP_NODELAY to ensure each write becomes a separate TCP segment
    target.set_nodelay(true)?;

    // --- Send SOCKS5 success reply ---
    // Use 0.0.0.0:0 as bound address (doesn't matter for CONNECT)
    client
        .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;

    // --- Bidirectional relay with first-write fragmentation ---
    relay_with_fragmentation(client, &mut target, fragment_permit).await?;

    Ok(())
}

/// Bidirectional relay between client and target.
/// The first write from client to target (TLS ClientHello) is fragmented at the TLS record header boundary.
async fn relay_with_fragmentation(
    client: &mut TcpStream,
    target: &mut TcpStream,
    fragment_permit: Option<OwnedSemaphorePermit>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (mut client_read, mut client_write) = tokio::io::split(client);
    let (mut target_read, mut target_write) = tokio::io::split(target);

    // Client → Target (with fragmentation on first write)
    let client_to_target = async move {
        let mut buf = vec![0u8; 65536];
        let mut first_write = true;
        let mut fragment_permit = fragment_permit;

        loop {
            let n = match client_read.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::ConnectionReset {
                        break;
                    }
                    return Err(e);
                }
            };

            if first_write && fragment_permit.is_some() && is_tls_client_hello(&buf[..n]) {
                first_write = false;
                let _permit = fragment_permit.take();
                // Fragment 1: TLS record header only (5 bytes) — DPI can't extract SNI from this.
                target_write.write_all(&buf[..FIRST_SPLIT]).await?;
                target_write.flush().await?;
                // Delay exceeds DPI reassembly timeout.
                tokio::time::sleep(std::time::Duration::from_millis(FRAGMENT_DELAY_MS)).await;
                // Fragment 2: rest of ClientHello including SNI — DPI already gave up reassembly.
                target_write.write_all(&buf[FIRST_SPLIT..n]).await?;
                target_write.flush().await?;
            } else {
                first_write = false;
                drop(fragment_permit.take());
                target_write.write_all(&buf[..n]).await?;
            }
        }
        target_write.shutdown().await?;
        Ok::<(), std::io::Error>(())
    };

    // Target → Client (straight relay, no fragmentation)
    let target_to_client = async move {
        let mut buf = vec![0u8; 65536];
        loop {
            let n = match target_read.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::ConnectionReset {
                        break;
                    }
                    return Err(e);
                }
            };
            client_write.write_all(&buf[..n]).await?;
        }
        client_write.shutdown().await?;
        Ok::<(), std::io::Error>(())
    };

    // Run both directions concurrently
    tokio::select! {
        result = client_to_target => { result?; }
        result = target_to_client => { result?; }
    }

    Ok(())
}

fn is_tls_client_hello(buf: &[u8]) -> bool {
    buf.len() > FIRST_SPLIT
        // TLS handshake record
        && buf[0] == 0x16
        // TLS record version family (TLS 1.0-1.3 ClientHello records use 0x03xx)
        && buf[1] == 0x03
        // Handshake message type: ClientHello
        && buf[5] == 0x01
}

#[cfg(test)]
mod tests {
    use super::is_tls_client_hello;

    #[test]
    fn detects_tls_client_hello_records() {
        let buf = [0x16, 0x03, 0x03, 0x02, 0x00, 0x01, 0x00];
        assert!(is_tls_client_hello(&buf));
    }

    #[test]
    fn rejects_http_first_writes() {
        assert!(!is_tls_client_hello(b"GET / HTTP/1.1\r\n"));
    }

    #[test]
    fn rejects_short_tls_record_headers() {
        assert!(!is_tls_client_hello(&[0x16, 0x03, 0x03, 0x02, 0x00]));
    }
}
