use super::{SocketConnectFailure, connect_socket};
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::{sync::Arc, time::Duration};

// Public test-only self-signed P-256 certificate and key for 127.0.0.1.
// Deliberately not trusted, and never used by a production listener.
const CERT: &str = concat!(
    "MIIBUjCB+qADAgECAgEBMAoGCCqGSM49BAMCMCgxJjAkBgNVBAMMHWZpeHR1cmUtdW50cnVzdGVk",
    "LWNlcnRpZmljYXRlMCAXDTIwMDEwMTAwMDAwMFoYDzIxMjAwMTAxMDAwMDAwWjAoMSYwJAYDVQQD",
    "DB1maXh0dXJlLXVudHJ1c3RlZC1jZXJ0aWZpY2F0ZTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IA",
    "BI89Bq8pXoqFGVoaVHvJv9q3AUo0xwOVS5oCet5xuE1SIh2vj6bdGUL2VDvJJdb+ffe6JzCcYBnb",
    "SUd8TqmE87SjEzARMA8GA1UdEQQIMAaHBH8AAAEwCgYIKoZIzj0EAwIDRwAwRAIgbWlGk4tB7lAN",
    "YiWNIwGBg9Jv+45kdJ89mHnjQofRrosCIBbFJ3TEJhRnZI4l11qIPzGFD0O6MQkFcImVfr0bpDGI",
);
const KEY: &str = concat!(
    "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgPuzvSVpOAcdfzWQM/HxDkywxOc5M",
    "GcF6/kIldDWyFKyhRANCAASPPQavKV6KhRlaGlR7yb/atwFKNMcDlUuaAnrecbhNUiIdr4+m3RlC",
    "9lQ7ySXW/n33uicwnGAZ20lHfE6phPO0",
);

#[tokio::test]
async fn websocket_untrusted_certificate_is_tls_not_transport() {
    let config = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(STANDARD.decode(CERT).unwrap())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(STANDARD.decode(KEY).unwrap())),
        )
        .unwrap(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fixture_url = format!(
        "wss://{}/?fixture-private-parameter",
        listener.local_addr().unwrap()
    );
    let server = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = socket.into_std().unwrap();
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        tokio::task::spawn_blocking(move || {
            let mut conn = rustls::ServerConnection::new(config).unwrap();
            let error = conn.complete_io(&mut socket).unwrap_err();
            assert!(
                matches!(
                    error
                        .get_ref()
                        .and_then(|cause| cause.downcast_ref::<rustls::Error>()),
                    Some(rustls::Error::AlertReceived(
                        rustls::AlertDescription::UnknownCA
                    ))
                ),
                "client must reject the certificate as untrusted: {error:?}"
            );
        })
        .await
        .unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(connect_socket(fixture_url, None), server)
    })
    .await
    .unwrap();
    let error = result.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<SocketConnectFailure>(),
        Some(SocketConnectFailure::Tls)
    ));
    assert_eq!(error.to_string(), "WebSocket TLS handshake failed");
    assert!(!format!("{error:?}").contains("fixture-private-parameter"));
}

#[tokio::test]
async fn websocket_connection_refused_is_transport_not_tls() {
    // Drop a real loopback listener before connecting. A bound but
    // non-listening socket can leave the connection pending on macOS.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("wss://{}/", listener.local_addr().unwrap());
    drop(listener);
    let error = tokio::time::timeout(Duration::from_secs(5), connect_socket(address, None))
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<SocketConnectFailure>(),
        Some(SocketConnectFailure::Transport)
    ));
    assert_eq!(error.to_string(), "WebSocket transport connection failed");
}
