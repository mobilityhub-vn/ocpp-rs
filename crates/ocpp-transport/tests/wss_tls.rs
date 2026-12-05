//! `wss://` over rustls: the library's client against a local TLS server whose
//! certificates are made at run time.
//!
//! The client trusts the platform's root certificates, or those in the file
//! `SSL_CERT_FILE` names. These tests set that variable for the whole process,
//! which is why they have a test binary of their own. No test installs a
//! process-wide rustls `CryptoProvider`: the client must not need one.

use std::sync::{Arc, OnceLock};

use futures_util::StreamExt;
use ocpp_transport::websocket::{client::connect, server::accept_connection};
use ocpp_transport::{TransportConfig, TransportError};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, SanType};
use rustls::crypto::{ring, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ServerConfig;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

type Ca = CertifiedIssuer<'static, KeyPair>;

fn new_ca(name: &str) -> Ca {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.distinguished_name.push(DnType::CommonName, name);
    CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap()
}

/// The CA the client trusts. The first call makes it and points
/// `SSL_CERT_FILE` at it; every test calls this before it starts a runtime.
fn trusted_ca() -> &'static Ca {
    static CA: OnceLock<Ca> = OnceLock::new();
    CA.get_or_init(|| {
        let ca = new_ca("wss test CA");
        let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("wss_tls_ca.pem");
        std::fs::write(&path, ca.as_ref().pem()).unwrap();
        std::env::set_var("SSL_CERT_FILE", &path);
        std::env::remove_var("SSL_CERT_DIR");
        ca
    })
}

/// Parameters of a server certificate for `127.0.0.1`.
fn for_loopback() -> CertificateParams {
    let mut params = CertificateParams::default();
    params.subject_alt_names = vec![SanType::IpAddress([127, 0, 0, 1].into())];
    params
}

/// Listens on loopback with a certificate signed by `ca` and echoes one frame.
/// Returns the URL to connect to.
async fn tls_echo_server(ca: &Ca, params: CertificateParams) -> String {
    let key = KeyPair::generate().unwrap();
    let certificate: CertificateDer<'static> = params.signed_by(&key, ca).unwrap().into();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));

    #[allow(deprecated)] // the provider the client uses
    let provider = Arc::new(ring::default_provider());
    let tls = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        // A client that refuses the certificate ends the handshake here.
        let Ok(tls) = acceptor.accept(tcp).await else {
            return;
        };
        let mut connection = accept_connection(tls, &TransportConfig::default())
            .await
            .unwrap();
        let frame = connection.receive_message().await.unwrap().unwrap();
        connection.send_message(frame).await.unwrap();
        // Keep the socket open until the client closes it.
        let mut socket = connection.into_inner();
        while let Some(Ok(_)) = socket.next().await {}
        let _ = socket.close(None).await;
    });

    format!("wss://{address}/ocpp/CP001")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// The error of connecting to a server that presents `params` signed by `ca`.
fn refusal(ca: &Ca, params: CertificateParams) -> TransportError {
    runtime().block_on(async {
        let url = tls_echo_server(ca, params).await;
        let config = TransportConfig::default();
        match connect(&url, &config.sub_protocols, &config).await {
            Ok(_) => panic!("the certificate should have been refused"),
            Err(error) => error,
        }
    })
}

#[test]
fn a_trusted_server_exchanges_a_frame() {
    let ca = trusted_ca();
    runtime().block_on(async {
        let url = tls_echo_server(ca, for_loopback()).await;
        let config = TransportConfig::default();
        let mut connection = connect(&url, &config.sub_protocols, &config)
            .await
            .expect("wss connect with no setup by the application");
        assert_eq!(
            connection.connection_info().sub_protocol.as_deref(),
            Some("ocpp1.6")
        );

        let frame = r#"[2,"1","Heartbeat",{}]"#;
        connection.send_message(frame.to_string()).await.unwrap();
        assert_eq!(
            connection.receive_message().await.unwrap().as_deref(),
            Some(frame)
        );
        connection.close().await.unwrap();
    });
    assert!(
        CryptoProvider::get_default().is_none(),
        "connecting must not install a process-wide provider"
    );
}

#[test]
fn an_untrusted_certificate_is_a_tls_error() {
    trusted_ca();
    let error = refusal(&new_ca("another CA"), for_loopback());
    assert!(
        matches!(&error, TransportError::TlsError { message } if message.contains("certificate")),
        "{error:?}"
    );
}

/// rustls compares the server's name with the subjectAltName only. A
/// certificate that names the server in its commonName alone is refused.
#[test]
fn a_name_in_the_common_name_alone_is_a_tls_error() {
    let ca = trusted_ca();
    let mut params = CertificateParams::default();
    params
        .distinguished_name
        .push(DnType::CommonName, "127.0.0.1");
    let error = refusal(ca, params);
    assert!(
        matches!(&error, TransportError::TlsError { message } if message.contains("certificate")),
        "{error:?}"
    );
}
