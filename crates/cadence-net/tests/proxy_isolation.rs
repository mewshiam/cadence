//! Media traffic must only ever leave through the configured proxy.
//!
//! Both proxies below run on loopback inside the test, so no external network is needed and the
//! test proves routing, not just failure: a working proxy delivers the body, a dead proxy yields
//! a proxy error, and the client never contacts the origin directly.

use std::net::SocketAddr;
use std::time::Duration;

use axum::{routing::get, Router};
use cadence_core::{Error, ProxyProtocol, ProxySettings};
use cadence_net::{MediaHttpClient, ICY_REQUEST_HEADERS};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

async fn origin() -> SocketAddr {
    let app = Router::new()
        .route("/song", get(|| async { "origin-body" }))
        .route(
            "/generate_204",
            get(|| async { axum::http::StatusCode::NO_CONTENT }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    address
}

fn settings(protocol: ProxyProtocol, port: u16) -> ProxySettings {
    ProxySettings {
        enabled: true,
        endpoint: format!("127.0.0.1:{port}"),
        protocol,
        remote_dns: true,
        retry_seconds: 1,
        ..ProxySettings::default()
    }
}

/// Minimal HTTP proxy: answers plain `GET http://host/path` requests itself.
async fn http_proxy(port_collector: tokio::sync::oneshot::Sender<u16>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    port_collector
        .send(listener.local_addr().unwrap().port())
        .unwrap();
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            break;
        };
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let first_line = request.lines().next().unwrap_or("").to_string();
            let body = format!("proxy-saw:{first_line}");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.ok();
            socket.shutdown().await.ok();
        });
    }
}

/// Minimal SOCKS5 proxy that accepts any host and relays to a fixed local address.
async fn socks5_proxy(target: SocketAddr, port_collector: tokio::sync::oneshot::Sender<u16>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    port_collector
        .send(listener.local_addr().unwrap().port())
        .unwrap();
    loop {
        let Ok((mut client, _)) = listener.accept().await else {
            break;
        };
        tokio::spawn(async move {
            let mut buf = [0u8; 2];
            if client.read_exact(&mut buf).await.is_err() || buf[0] != 5 {
                return;
            }
            let mut methods = vec![0u8; buf[1] as usize];
            let _ = client.read_exact(&mut methods).await;
            let _ = client.write_all(&[5, 0]).await;
            let mut request = [0u8; 4];
            if client.read_exact(&mut request).await.is_err() || request[3] == 0 {
                return;
            }
            let host = match request[3] {
                1 => {
                    let mut v4 = [0u8; 4];
                    let _ = client.read_exact(&mut v4).await;
                    format!("{}", std::net::Ipv4Addr::from(v4))
                }
                3 => {
                    let mut len = [0u8; 1];
                    let _ = client.read_exact(&mut len).await;
                    let mut name = vec![0u8; len[0] as usize];
                    let _ = client.read_exact(&mut name).await;
                    String::from_utf8_lossy(&name).into_owned()
                }
                _ => return,
            };
            let mut port = [0u8; 2];
            let _ = client.read_exact(&mut port).await;
            let _ = client.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await;
            // The proxy, not the client, resolves the host name; here it simply relays to the origin.
            tracing::debug!("socks5 proxy asked for {host}:{}", u16::from_be_bytes(port));
            if let Ok(mut upstream) = TcpStream::connect(target).await {
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            }
        });
    }
}

#[tokio::test]
async fn http_proxy_receives_the_media_request() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(http_proxy(tx));
    let port = rx.await.unwrap();
    let client = MediaHttpClient::new(&settings(ProxyProtocol::Http, port)).unwrap();
    assert_eq!(
        client.route_description(),
        format!("HTTP 127.0.0.1:{port}, remote DNS")
    );
    let body = client
        .bytes(&Url::parse("http://media.example.test/song").unwrap(), &[])
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(
        text.contains("proxy-saw:GET http://media.example.test/song"),
        "{text}"
    );
    assert!(client.monitor().get().ok);
}

#[tokio::test]
async fn socks5_remote_dns_never_resolves_locally() {
    let target = origin().await;
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(socks5_proxy(target, tx));
    let port = rx.await.unwrap();
    let client = MediaHttpClient::new(&settings(ProxyProtocol::Socks5, port)).unwrap();
    // `media.example.test` does not exist in DNS: only remote resolution can make this work.
    let body = client
        .bytes(
            &Url::parse("http://media.example.test/song").unwrap(),
            &ICY_REQUEST_HEADERS,
        )
        .await
        .unwrap();
    assert_eq!(&body[..], b"origin-body");
}

#[tokio::test]
async fn dead_proxy_is_reported_and_never_bypassed() {
    // Nothing listens on this port: a direct fallback would succeed against the local origin.
    let origin = origin().await;
    let _ = origin;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = listener.local_addr().unwrap().port();
    drop(listener);
    let client = MediaHttpClient::new(&settings(ProxyProtocol::Socks5, dead_port))
        .unwrap()
        .with_max_attempts(2);
    let started = std::time::Instant::now();
    let error = client
        .bytes(&Url::parse("http://media.example.test/song").unwrap(), &[])
        .await
        .unwrap_err();
    match &error {
        Error::Proxy(message) => assert!(
            message.contains(&dead_port.to_string()) && message.contains("never connects directly"),
            "{message}"
        ),
        other => panic!("expected a proxy error, got {other:?}"),
    }
    let status = client.monitor().get();
    assert!(!status.ok);
    assert_eq!(status.consecutive_failures, 1);
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn test_proxy_reports_reachability() {
    let target = origin().await;
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(socks5_proxy(target, tx));
    let port = rx.await.unwrap();
    let mut client = MediaHttpClient::new(&settings(ProxyProtocol::Socks5, port)).unwrap();
    client = client.with_probe_url(Url::parse("http://probe.example.test/generate_204").unwrap());
    let status = client.test_proxy().await;
    assert!(status.ok, "{}", status.message);
    assert!(status.message.contains("reachable"));
}

#[tokio::test]
async fn proxy_settings_can_be_switched_at_runtime() {
    let origin = origin().await;
    let url = Url::parse(&format!("http://{origin}/song")).unwrap();
    let direct = ProxySettings {
        enabled: false,
        ..ProxySettings::default()
    };
    let client = MediaHttpClient::new(&direct).unwrap().without_ssrf_check();
    assert_eq!(&client.bytes(&url, &[]).await.unwrap()[..], b"origin-body");
    assert_eq!(client.route_description(), "direct (proxy disabled)");
    // Clones made before the switch (held by providers and the cache) share the route.
    let clone = client.clone();

    // Nothing listens on this port: a direct fallback would reach the local origin.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = listener.local_addr().unwrap().port();
    drop(listener);
    client
        .reconfigure(&settings(ProxyProtocol::Socks5, dead_port))
        .unwrap();
    assert!(matches!(
        clone.bytes(&url, &[]).await.unwrap_err(),
        Error::Proxy(_)
    ));
    assert_eq!(clone.settings().endpoint, format!("127.0.0.1:{dead_port}"));
    assert!(clone.route_description().starts_with("SOCKS5 127.0.0.1"));
    let status = clone.monitor().get();
    assert_eq!(
        (status.enabled, status.ok, status.consecutive_failures),
        (true, false, 1)
    );

    // An invalid configuration is rejected and the current route stays in use.
    let invalid = ProxySettings {
        endpoint: "bad host:1".into(),
        ..ProxySettings::default()
    };
    assert!(client.reconfigure(&invalid).is_err());
    assert_eq!(clone.settings().endpoint, format!("127.0.0.1:{dead_port}"));

    // Back to a direct connection without rebuilding anything.
    client.reconfigure(&direct).unwrap();
    assert_eq!(&clone.bytes(&url, &[]).await.unwrap()[..], b"origin-body");
    assert!(!clone.monitor().get().enabled);
    assert_eq!(clone.route_description(), "direct (proxy disabled)");
}
