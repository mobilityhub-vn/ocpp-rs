//! End-to-end OCPP 1.6J Security extension test (security whitepaper edition 2).
//!
//! Wires a real `OcppServer` (CSMS) and a real `ChargePoint` together over a
//! loopback WebSocket and drives the extension's CSMS to CP messages through
//! the generic `OcppServer::call`, asserting what the CSMS actually observes on
//! the wire:
//!
//!   1. `InstallCertificate` → `GetInstalledCertificateIds` → `GetLog`: the CP
//!      stores the root, reports its hash data under the 1.6J key, accepts the
//!      log request with a file name, and the CSMS then receives
//!      `LogStatusNotification(Uploading)` and `(Uploaded)`, each carrying the
//!      `GetLog`'s `requestId` (N01, M03, M05).
//!   2. `DeleteCertificate` removes what was installed, and an
//!      `ExtendedTriggerMessage(LogStatusNotification)` on the now idle station
//!      reports `Idle` without a `requestId` (M04, N01.FR.12).
//!   3. A CP-initiated `SignCertificate` answered by a CSMS-initiated
//!      `CertificateSigned` (A02/A03), and a `SignedUpdateFirmware` that streams
//!      `SignedFirmwareStatusNotification`s to `Installed` followed by the
//!      `FirmwareUpdated` security event (L01, A04).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ocpp_cp::{ChargePoint, ChargePointConfig};
use ocpp_messages::v16j::{
    BootNotificationRequest, BootNotificationResponse, CertificateSignedRequest,
    DeleteCertificateRequest, ExtendedTriggerMessageRequest, GetInstalledCertificateIdsRequest,
    GetLogRequest, HeartbeatRequest, HeartbeatResponse, InstallCertificateRequest,
    LogStatusNotificationRequest, LogStatusNotificationResponse, RegistrationStatus,
    SecurityEventNotificationRequest, SecurityEventNotificationResponse, SignCertificateRequest,
    SignCertificateResponse, SignedFirmwareStatusNotificationRequest,
    SignedFirmwareStatusNotificationResponse, SignedUpdateFirmwareRequest,
    StatusNotificationRequest, StatusNotificationResponse,
};
use ocpp_messages::ActionDispatcher;
use ocpp_transport::server::OcppServer;
use ocpp_transport::{DispatchHandler, TransportConfig};
use ocpp_types::v16j::{
    CertificateSignedStatus, CertificateUse, DeleteCertificateStatus, FirmwareStatus, FirmwareType,
    GenericStatus, GetInstalledCertificatesStatus, InstallCertificateStatus, LogParameters,
    LogStatus, LogType, MessageTrigger, TriggerMessageStatus, UpdateFirmwareStatus,
    UploadLogStatus,
};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// Bound on how long a message may take to reach the CSMS before the test gives
/// up. Generous so a loaded CI box doesn't flake.
const WAIT: Duration = Duration::from_secs(5);

const ROOT_CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----\nMIIBkTCB+wIJAKHBfpegPjMCMA0GCSqGSIb3DQEBCwUAMBExDzANBgNVBAMMBnJv\nb3QtYTAeFw0yNjAxMDEwMDAwMDBaFw0zNjAxMDEwMDAwMDBaMBExDzANBgNVBAMM\n-----END CERTIFICATE-----";
const SIGNED_CHAIN: &str = "-----BEGIN CERTIFICATE-----\nMIIBkTCB+wIJAKHBfpegPjMDMA0GCSqGSIb3DQEBCwUAMBExDzANBgNVBAMMBnJv\nb3QtYjAeFw0yNjAxMDEwMDAwMDBaFw0zNjAxMDEwMDAwMDBaMBExDzANBgNVBAMM\n-----END CERTIFICATE-----";

/// What the CSMS saw the charge point send, in arrival order.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    Log(UploadLogStatus, Option<i32>),
    Firmware(FirmwareStatus, Option<i32>),
    Event(String),
    SignCertificate,
}

/// A CSMS dispatcher that acknowledges the boot sequence and the security
/// extension's CP to CSMS messages, recording each one on `seen`.
fn recording_csms_dispatcher(seen: mpsc::UnboundedSender<Seen>) -> ActionDispatcher {
    let mut d = ActionDispatcher::new();

    d.on(|_req: BootNotificationRequest| async move {
        Ok(BootNotificationResponse {
            current_time: chrono::Utc::now(),
            interval: 300,
            status: RegistrationStatus::Accepted,
        })
    });
    d.on(|_req: HeartbeatRequest| async move {
        Ok(HeartbeatResponse {
            current_time: chrono::Utc::now(),
        })
    });
    d.on(|_req: StatusNotificationRequest| async move { Ok(StatusNotificationResponse {}) });
    {
        let seen = seen.clone();
        d.on(move |req: LogStatusNotificationRequest| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(Seen::Log(req.status, req.request_id));
                Ok(LogStatusNotificationResponse {})
            }
        });
    }
    {
        let seen = seen.clone();
        d.on(move |req: SignedFirmwareStatusNotificationRequest| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(Seen::Firmware(req.status, req.request_id));
                Ok(SignedFirmwareStatusNotificationResponse {})
            }
        });
    }
    {
        let seen = seen.clone();
        d.on(move |req: SecurityEventNotificationRequest| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(Seen::Event(req.event_type));
                Ok(SecurityEventNotificationResponse {})
            }
        });
    }
    {
        let seen = seen.clone();
        d.on(move |_req: SignCertificateRequest| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(Seen::SignCertificate);
                Ok(SignCertificateResponse {
                    status: GenericStatus::Accepted,
                })
            }
        });
    }

    d
}

async fn start_csms(dispatcher: ActionDispatcher) -> (OcppServer, SocketAddr) {
    let handler = Arc::new(DispatchHandler::new(Arc::new(dispatcher)));
    let (mut server, _events) = OcppServer::new(TransportConfig::default(), handler);
    server.start("127.0.0.1:0").await.expect("server start");
    let addr = server.local_addr().expect("server local addr");
    (server, addr)
}

fn cp_config(addr: SocketAddr, id: &str) -> ChargePointConfig {
    {
        let mut cfg = ChargePointConfig::default();
        cfg.charge_point_id = id.to_string();
        cfg.central_system_url = format!("ws://{addr}");
        cfg.connector_count = 1;
        // No background reconnect storm racing the assertions.
        cfg.auto_reconnect = false;
        // Keep the meter sampler quiet so it doesn't interleave with the asserts.
        cfg.meter_values_interval = 3600;
        cfg
    }
}

/// Connect a charge point to a fresh CSMS and return both halves plus the
/// channel of what the CSMS sees.
async fn connected(id: &str) -> (OcppServer, ChargePoint, mpsc::UnboundedReceiver<Seen>) {
    let (seen_tx, seen_rx) = mpsc::unbounded_channel();
    let (server, addr) = start_csms(recording_csms_dispatcher(seen_tx)).await;
    let cp = ChargePoint::new(cp_config(addr, id)).expect("build charge point");
    cp.connect().await.expect("connect + boot sequence");
    assert!(
        server.is_cp_connected(id),
        "the CSMS must be able to route CALLs to the booted CP"
    );
    (server, cp, seen_rx)
}

/// Pull what the CSMS saw until `last` arrives, returning everything up to and
/// including it.
async fn seen_until(rx: &mut mpsc::UnboundedReceiver<Seen>, last: &Seen) -> Vec<Seen> {
    let mut seen = Vec::new();
    loop {
        let next = timeout(WAIT, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("the CSMS never saw {last:?}; got {seen:?}"))
            .expect("seen channel open");
        let done = &next == last;
        seen.push(next);
        if done {
            return seen;
        }
    }
}

#[tokio::test]
async fn csms_install_certificate_then_list_it_then_get_log_streams_log_status() {
    let cp_id = "CP_SEC_LOG_01";
    let (mut server, cp, mut seen) = connected(cp_id).await;

    // 1. InstallCertificate (M05): a Central System root is stored.
    let installed = server
        .call(
            cp_id,
            InstallCertificateRequest {
                certificate_type: CertificateUse::CentralSystemRootCertificate,
                certificate: ROOT_CERTIFICATE.to_string(),
            },
        )
        .await
        .expect("InstallCertificate resolves");
    assert_eq!(installed.status, InstallCertificateStatus::Accepted);

    // 2. GetInstalledCertificateIds (M03): the root is listed under the 1.6J
    //    `certificateHashData` key, and an empty type reports NotFound.
    let listed = server
        .call(
            cp_id,
            GetInstalledCertificateIdsRequest {
                certificate_type: CertificateUse::CentralSystemRootCertificate,
            },
        )
        .await
        .expect("GetInstalledCertificateIds resolves");
    assert_eq!(listed.status, GetInstalledCertificatesStatus::Accepted);
    let hashes = listed
        .certificate_hash_data
        .expect("an Accepted list carries the hash data");
    assert_eq!(hashes.len(), 1, "exactly the root that was installed");
    assert!(!hashes[0].serial_number.is_empty());

    let none = server
        .call(
            cp_id,
            GetInstalledCertificateIdsRequest {
                certificate_type: CertificateUse::ManufacturerRootCertificate,
            },
        )
        .await
        .expect("GetInstalledCertificateIds resolves");
    assert_eq!(none.status, GetInstalledCertificatesStatus::NotFound);
    assert!(none.certificate_hash_data.is_none());

    // 3. GetLog (N01): Accepted with a file name, then the CP reports the upload.
    let log = server
        .call(
            cp_id,
            GetLogRequest {
                log_type: LogType::SecurityLog,
                request_id: 31,
                log: LogParameters {
                    remote_location: "ftp://logs.example.test/upload".to_string(),
                    oldest_timestamp: None,
                    latest_timestamp: None,
                },
                retries: None,
                retry_interval: None,
            },
        )
        .await
        .expect("GetLog resolves");
    assert_eq!(log.status, LogStatus::Accepted);
    assert_eq!(log.filename.as_deref(), Some("security_31.log"));

    // The CSMS observes Uploading then Uploaded, both for requestId 31.
    let stream = seen_until(&mut seen, &Seen::Log(UploadLogStatus::Uploaded, Some(31))).await;
    assert_eq!(
        stream,
        [
            Seen::Log(UploadLogStatus::Uploading, Some(31)),
            Seen::Log(UploadLogStatus::Uploaded, Some(31)),
        ]
    );

    // 4. DeleteCertificate (M04) removes what was installed...
    let deleted = server
        .call(
            cp_id,
            DeleteCertificateRequest {
                certificate_hash_data: hashes[0].clone(),
            },
        )
        .await
        .expect("DeleteCertificate resolves");
    assert_eq!(deleted.status, DeleteCertificateStatus::Accepted);
    let gone = server
        .call(
            cp_id,
            GetInstalledCertificateIdsRequest {
                certificate_type: CertificateUse::CentralSystemRootCertificate,
            },
        )
        .await
        .expect("GetInstalledCertificateIds resolves");
    assert_eq!(gone.status, GetInstalledCertificatesStatus::NotFound);

    // 5. ...and an ExtendedTriggerMessage(LogStatusNotification) on the idle
    //    station reports Idle with no requestId (N01.FR.12).
    let trigger = server
        .call(
            cp_id,
            ExtendedTriggerMessageRequest {
                requested_message: MessageTrigger::LogStatusNotification,
                connector_id: None,
            },
        )
        .await
        .expect("ExtendedTriggerMessage resolves");
    assert_eq!(trigger.status, TriggerMessageStatus::Accepted);
    seen_until(&mut seen, &Seen::Log(UploadLogStatus::Idle, None)).await;

    cp.disconnect().await.expect("disconnect");
    server.stop().await.expect("server stop");
}

#[tokio::test]
async fn cp_sign_certificate_is_answered_by_certificate_signed() {
    let cp_id = "CP_SEC_CERT_01";
    let (mut server, cp, mut seen) = connected(cp_id).await;

    // A02: the CP asks for a certificate; the CSMS accepts the CSR...
    assert_eq!(
        cp.sign_certificate()
            .await
            .expect("SignCertificate resolves"),
        GenericStatus::Accepted
    );
    seen_until(&mut seen, &Seen::SignCertificate).await;
    assert!(
        cp.pending_csr().await.is_some(),
        "awaiting the signed chain"
    );

    // ...and delivers the signed chain in a CertificateSigned CALL.
    let signed = server
        .call(
            cp_id,
            CertificateSignedRequest {
                certificate_chain: SIGNED_CHAIN.to_string(),
            },
        )
        .await
        .expect("CertificateSigned resolves");
    assert_eq!(signed.status, CertificateSignedStatus::Accepted);
    assert_eq!(cp.pending_csr().await, None, "correlated and cleared");
    assert_eq!(
        cp.charge_point_certificate().await.as_deref(),
        Some(SIGNED_CHAIN)
    );

    // A chain that is not a certificate is Rejected and reported as an event.
    let bad = server
        .call(
            cp_id,
            CertificateSignedRequest {
                certificate_chain: "not a certificate".to_string(),
            },
        )
        .await
        .expect("CertificateSigned resolves");
    assert_eq!(bad.status, CertificateSignedStatus::Rejected);
    seen_until(
        &mut seen,
        &Seen::Event("InvalidChargePointCertificate".to_string()),
    )
    .await;

    cp.disconnect().await.expect("disconnect");
    server.stop().await.expect("server stop");
}

#[tokio::test]
async fn csms_signed_update_firmware_streams_status_notifications_to_installed() {
    let cp_id = "CP_SEC_FW_01";
    let (mut server, cp, mut seen) = connected(cp_id).await;

    // A usable signing certificate: the request is Accepted.
    let accepted = server
        .call(
            cp_id,
            SignedUpdateFirmwareRequest {
                request_id: 44,
                firmware: FirmwareType {
                    location: "https://fw.example.test/fw.bin".to_string(),
                    retrieve_date_time: chrono::Utc::now(),
                    signing_certificate: ROOT_CERTIFICATE.to_string(),
                    install_date_time: None,
                    signature: "c2lnbmF0dXJl".to_string(),
                },
                retries: None,
                retry_interval: None,
            },
        )
        .await
        .expect("SignedUpdateFirmware resolves");
    assert_eq!(accepted.status, UpdateFirmwareStatus::Accepted);

    // The CSMS then sees the whole stream, each status carrying requestId 44,
    // and the critical FirmwareUpdated event after the final status.
    let stream = seen_until(&mut seen, &Seen::Event("FirmwareUpdated".to_string())).await;
    let fw = |status| Seen::Firmware(status, Some(44));
    assert_eq!(
        stream,
        [
            fw(FirmwareStatus::Downloading),
            fw(FirmwareStatus::Downloaded),
            fw(FirmwareStatus::SignatureVerified),
            fw(FirmwareStatus::Installing),
            fw(FirmwareStatus::Installed),
            Seen::Event("FirmwareUpdated".to_string()),
        ]
    );

    // An unusable signing certificate is refused up front, with the event.
    let invalid = server
        .call(
            cp_id,
            SignedUpdateFirmwareRequest {
                request_id: 45,
                firmware: FirmwareType {
                    location: "https://fw.example.test/fw.bin".to_string(),
                    retrieve_date_time: chrono::Utc::now(),
                    signing_certificate: "not a certificate".to_string(),
                    install_date_time: None,
                    signature: "c2lnbmF0dXJl".to_string(),
                },
                retries: None,
                retry_interval: None,
            },
        )
        .await
        .expect("SignedUpdateFirmware resolves");
    assert_eq!(invalid.status, UpdateFirmwareStatus::InvalidCertificate);
    seen_until(
        &mut seen,
        &Seen::Event("InvalidFirmwareSigningCertificate".to_string()),
    )
    .await;

    cp.disconnect().await.expect("disconnect");
    server.stop().await.expect("server stop");
}
