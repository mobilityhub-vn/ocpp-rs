//! `wss://`: the library's client against a local TLS server whose certificates
//! are made at run time. The client's backend is the one the build has
//! (`native-tls`, `rustls` or none); the server is rustls in every build.
//!
//! The client trusts the platform's root certificates, or, with rustls and with
//! OpenSSL, those in the file `SSL_CERT_FILE` names. These tests set that
//! variable for the whole process, which is why they have a test binary of their
//! own. `native-tls` outside Linux reads the system keychain instead, so the
//! tests that need a trusted CA are ignored there. No test installs a
//! process-wide rustls `CryptoProvider`: the client must not need one.

/// A build without a TLS backend says so instead of connecting.
#[cfg(not(any(feature = "native-tls", feature = "rustls")))]
#[tokio::test]
async fn wss_without_a_tls_backend_is_a_tls_error() {
    use ocpp_transport::{websocket::client::connect, TransportConfig, TransportError};

    let config = TransportConfig::default();
    let result = connect(
        "wss://127.0.0.1:9/ocpp/CP001",
        &config.sub_protocols,
        &config,
    )
    .await;
    assert!(
        matches!(&result, Err(TransportError::TlsError { message }) if message.contains("no TLS backend")),
        "{:?}",
        result.err()
    );
}

#[cfg(any(feature = "native-tls", feature = "rustls"))]
mod with_a_backend {
    use std::sync::{Arc, OnceLock};

    use futures_util::StreamExt;
    use ocpp_transport::websocket::{client::connect, server::accept_connection};
    use ocpp_transport::{TransportConfig, TransportError};
    use rcgen::{
        BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, SanType,
    };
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
    /// Returns the URL to connect to, which names the server `host`.
    async fn tls_echo_server(ca: &Ca, params: CertificateParams, host: &str) -> String {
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

        format!("wss://{host}:{}/ocpp/CP001", address.port())
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// The error of connecting to `host`, which presents `params` signed by `ca`.
    fn refusal(ca: &Ca, params: CertificateParams, host: &str) -> TransportError {
        runtime().block_on(async {
            let url = tls_echo_server(ca, params, host).await;
            let config = TransportConfig::default();
            match connect(&url, &config.sub_protocols, &config).await {
                Ok(_) => panic!("the certificate should have been refused"),
                Err(error) => error,
            }
        })
    }

    #[test]
    #[cfg_attr(
        all(feature = "native-tls", not(target_os = "linux")),
        ignore = "native-tls does not read SSL_CERT_FILE here"
    )]
    fn a_trusted_server_exchanges_a_frame() {
        let ca = trusted_ca();
        runtime().block_on(async {
            let url = tls_echo_server(ca, for_loopback(), "127.0.0.1").await;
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
        let error = refusal(&new_ca("another CA"), for_loopback(), "127.0.0.1");
        assert!(
            matches!(&error, TransportError::TlsError { message } if message.contains("certificate")),
            "{error:?}"
        );
    }

    /// A certificate that names the server in its commonName alone, with no
    /// subjectAltName: what the OCPP 1.6J security whitepaper describes for a
    /// Central System.
    fn named_in_common_name(name: &str) -> CertificateParams {
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, name);
        params
    }

    /// rustls compares the server's name with the subjectAltName only.
    #[cfg(not(feature = "native-tls"))]
    #[test]
    fn rustls_refuses_a_name_in_the_common_name_alone() {
        let ca = trusted_ca();
        let error = refusal(ca, named_in_common_name("localhost"), "localhost");
        assert!(
            matches!(&error, TransportError::TlsError { message } if message.contains("certificate")),
            "{error:?}"
        );
    }

    /// OpenSSL before 4.1 reads the commonName for a DNS name when there is no
    /// subjectAltName, so a Central System set up the whitepaper's way stays
    /// reachable with the default backend. OpenSSL 4.1 stopped doing that: if this
    /// fails on a newer system, the 1.1.0 notes say why.
    #[cfg(all(feature = "native-tls", target_os = "linux"))]
    #[test]
    fn native_tls_accepts_a_dns_name_in_the_common_name_alone() {
        let ca = trusted_ca();
        runtime().block_on(async {
            let url = tls_echo_server(ca, named_in_common_name("localhost"), "localhost").await;
            let config = TransportConfig::default();
            let mut connection = connect(&url, &config.sub_protocols, &config)
                .await
                .expect("a CN-only certificate with the right DNS name");
            connection.close().await.unwrap();
        });
    }

    /// The name is checked: a certificate of the trusted CA for another server is
    /// refused.
    #[test]
    fn another_name_in_the_common_name_is_a_tls_error() {
        let ca = trusted_ca();
        let error = refusal(ca, named_in_common_name("another.example"), "localhost");
        assert!(
            matches!(&error, TransportError::TlsError { message } if message.contains("certificate")),
            "{error:?}"
        );
    }

    /// An IP address is matched against the subjectAltName only, by every
    /// backend.
    #[test]
    fn an_ip_address_in_the_common_name_alone_is_a_tls_error() {
        let ca = trusted_ca();
        let error = refusal(ca, named_in_common_name("127.0.0.1"), "127.0.0.1");
        assert!(
            matches!(&error, TransportError::TlsError { message } if message.contains("certificate")),
            "{error:?}"
        );
    }
}
