use bypass_core::proxy::{self, ProxyHandle};
use std::net::{Ipv4Addr, Ipv6Addr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn authenticate_socks5(stream: &mut TcpStream, handle: &ProxyHandle) {
    stream.write_all(&[0x05, 0x01, 0x02]).await.unwrap();
    let mut method_reply = [0u8; 2];
    stream.read_exact(&mut method_reply).await.unwrap();
    assert_eq!(method_reply, [0x05, 0x02], "Should select RFC 1929 auth");

    let user = handle.username().as_bytes();
    let pass = handle.password().as_bytes();
    let mut auth_req = Vec::with_capacity(3 + user.len() + pass.len());
    auth_req.push(0x01);
    auth_req.push(user.len() as u8);
    auth_req.extend_from_slice(user);
    auth_req.push(pass.len() as u8);
    auth_req.extend_from_slice(pass);
    stream.write_all(&auth_req).await.unwrap();

    let mut auth_reply = [0u8; 2];
    stream.read_exact(&mut auth_reply).await.unwrap();
    assert_eq!(auth_reply, [0x01, 0x00], "Should accept valid credentials");
}

#[tokio::test]
async fn proxy_starts_and_listens() {
    let handle = proxy::start_proxy().await.expect("Failed to start proxy");
    let port = handle.port();
    assert!(port > 0, "Proxy should bind to a valid port");
    assert_eq!(handle.username(), "hipago");
    assert_eq!(handle.password().len(), 32);

    // Should be able to connect
    let stream = TcpStream::connect(format!("127.0.0.1:{port}")).await;
    assert!(stream.is_ok(), "Should connect to proxy");

    handle.shutdown().await;
}

#[tokio::test]
async fn proxy_rejects_non_socks5() {
    let handle = proxy::start_proxy().await.unwrap();
    let port = handle.port();

    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();

    // Send invalid SOCKS version (0x04 instead of 0x05)
    stream.write_all(&[0x04, 0x01, 0x00]).await.unwrap();

    // Proxy should close/reset the connection for non-SOCKS5
    let mut buf = [0u8; 10];
    let result = stream.read(&mut buf).await;
    match result {
        Ok(0) => {}  // Clean close
        Err(_) => {} // Connection reset — also acceptable
        Ok(n) => panic!("Expected connection close, got {n} bytes"),
    }

    handle.shutdown().await;
}

#[tokio::test]
async fn proxy_rejects_unauthenticated_greeting() {
    let handle = proxy::start_proxy().await.unwrap();
    let port = handle.port();

    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();

    // SOCKS5 greeting offering only "no auth" (0x00)
    stream.write_all(&[0x05, 0x01, 0x00]).await.unwrap();

    let mut buf = [0u8; 2];
    stream.read_exact(&mut buf).await.unwrap();
    assert_eq!(buf, [0x05, 0xFF], "Should reject unauthenticated clients");

    handle.shutdown().await;
}

#[tokio::test]
async fn proxy_rejects_wrong_password() {
    let handle = proxy::start_proxy().await.unwrap();
    let port = handle.port();

    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();

    stream.write_all(&[0x05, 0x01, 0x02]).await.unwrap();
    let mut method_reply = [0u8; 2];
    stream.read_exact(&mut method_reply).await.unwrap();
    assert_eq!(method_reply, [0x05, 0x02]);

    let user = handle.username().as_bytes();
    let bad_pass = b"wrong-password";
    let mut auth_req = Vec::new();
    auth_req.push(0x01);
    auth_req.push(user.len() as u8);
    auth_req.extend_from_slice(user);
    auth_req.push(bad_pass.len() as u8);
    auth_req.extend_from_slice(bad_pass);
    stream.write_all(&auth_req).await.unwrap();

    let mut auth_reply = [0u8; 2];
    stream.read_exact(&mut auth_reply).await.unwrap();
    assert_eq!(auth_reply, [0x01, 0x01], "Should reject wrong password");

    handle.shutdown().await;
}

#[tokio::test]
async fn proxy_handles_socks5_handshake() {
    let handle = proxy::start_proxy().await.unwrap();
    let port = handle.port();

    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();

    authenticate_socks5(&mut stream, &handle).await;

    handle.shutdown().await;
}

#[tokio::test]
async fn proxy_blocks_ssrf_non_public_ips() {
    let handle = proxy::start_proxy().await.unwrap();
    let port = handle.port();

    for ip in [
        Ipv4Addr::new(127, 0, 0, 1),
        Ipv4Addr::new(169, 254, 169, 254),
        Ipv4Addr::new(10, 0, 0, 1),
    ] {
        let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .unwrap();
        authenticate_socks5(&mut stream, &handle).await;

        let mut req = vec![0x05, 0x01, 0x00, 0x01];
        req.extend_from_slice(&ip.octets());
        req.extend_from_slice(&80u16.to_be_bytes());
        stream.write_all(&req).await.unwrap();

        let mut reply = [0u8; 10];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply[0], 0x05);
        assert_eq!(reply[1], 0x02, "Expected ruleset block for {ip}");
    }

    for ip6 in [
        Ipv6Addr::LOCALHOST,
        Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 0x0001),
    ] {
        let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .unwrap();
        authenticate_socks5(&mut stream, &handle).await;

        let mut req = vec![0x05, 0x01, 0x00, 0x04];
        req.extend_from_slice(&ip6.octets());
        req.extend_from_slice(&80u16.to_be_bytes());
        stream.write_all(&req).await.unwrap();

        let mut reply = [0u8; 10];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply[0], 0x05);
        assert_eq!(reply[1], 0x02, "Expected ruleset block for {ip6}");
    }

    handle.shutdown().await;
}

#[tokio::test]
async fn proxy_connects_to_target_via_domain() {
    let handle = proxy::start_proxy().await.unwrap();
    let port = handle.port();

    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();

    authenticate_socks5(&mut stream, &handle).await;

    // CONNECT request to example.com:80 (domain type 0x03)
    let domain = b"example.com";
    let mut connect_req = vec![
        0x05, // SOCKS version
        0x01, // CONNECT command
        0x00, // Reserved
        0x03, // Address type: domain
        domain.len() as u8,
    ];
    connect_req.extend_from_slice(domain);
    connect_req.extend_from_slice(&80u16.to_be_bytes()); // Port 80
    stream.write_all(&connect_req).await.unwrap();

    // Read SOCKS5 reply
    let mut reply = [0u8; 10];
    stream.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[0], 0x05, "SOCKS5 version");
    assert_eq!(reply[1], 0x00, "Success status (0x00)");

    // Connection established — send HTTP request
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();

    // Read HTTP response
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response_str = String::from_utf8_lossy(&response);
    assert!(
        response_str.contains("HTTP/1.1"),
        "Should get HTTP response, got: {}",
        &response_str[..response_str.len().min(100)]
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn proxy_returns_error_for_unreachable_host() {
    let handle = proxy::start_proxy().await.unwrap();
    let port = handle.port();

    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();

    authenticate_socks5(&mut stream, &handle).await;

    // CONNECT to a domain that won't resolve
    let domain = b"this-domain-does-not-exist-xyz.invalid";
    let mut connect_req = vec![0x05, 0x01, 0x00, 0x03, domain.len() as u8];
    connect_req.extend_from_slice(domain);
    connect_req.extend_from_slice(&443u16.to_be_bytes());
    stream.write_all(&connect_req).await.unwrap();

    // Should get a failure reply (status != 0x00) or connection closed
    let mut reply = [0u8; 10];
    let result = stream.read_exact(&mut reply).await;
    if let Ok(_) = result {
        assert_ne!(reply[1], 0x00, "Should not succeed for invalid domain");
    }
    // Connection closed is also acceptable

    handle.shutdown().await;
}
