//! Tests of the OCPP 1.6J Security-extension handlers and send methods.
//!
//! Two kinds, both driving the real [`ChargePoint`] dispatcher (request schema
//! validation, handler, response schema validation) through `handle_message`:
//!
//! - **offline** tests need no socket: they read the reply and drain the
//!   `RemoteCommand` queue, which is exactly the "inbound handler never awaits a
//!   CSMS round trip" seam — the follow-up stream is a queued command;
//! - **connected** tests `connect()` to a tiny in-process mock CSMS that records
//!   every CALL the charge point sends, to pin the follow-up stream's order and
//!   `requestId` on the wire.

use std::collections::HashMap;

use chrono::Duration as ChronoDuration;
use futures_util::{SinkExt, StreamExt};
use ocpp_messages::{CallMessage, Message, MessageType, OcppAction};
use ocpp_transport::MessageHandler as _;
use ocpp_types::v16j::{
    DeleteCertificateStatus, FirmwareType, InstallCertificateStatus, LogParameters, LogType,
};
use ocpp_types::{CallErrorCode, CallResultMessage};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::v16j_certificates::{certificate_hash_data, CHARGE_POINT_SCOPE};
use crate::v16j_signed_firmware::EVENT_INVALID_FIRMWARE_SIGNING_CERTIFICATE;
use crate::ChargePointConfig;

const CERT_A: &str = "-----BEGIN CERTIFICATE-----\nMIIBkTCB+wIJAKHBfpegPjMCMA0GCSqGSIb3DQEBCwUAMBExDzANBgNVBAMMBnJv\nb3QtYTAeFw0yNjAxMDEwMDAwMDBaFw0zNjAxMDEwMDAwMDBaMBExDzANBgNVBAMM\n-----END CERTIFICATE-----";
const CERT_B: &str = "-----BEGIN CERTIFICATE-----\nMIIBkTCB+wIJAKHBfpegPjMDMA0GCSqGSIb3DQEBCwUAMBExDzANBgNVBAMMBnJv\nb3QtYjAeFw0yNjAxMDEwMDAwMDBaFw0zNjAxMDEwMDAwMDBaMBExDzANBgNVBAMM\n-----END CERTIFICATE-----";
const CSRC: CertificateUse = CertificateUse::CentralSystemRootCertificate;
const MRC: CertificateUse = CertificateUse::ManufacturerRootCertificate;

// ---------------------------------------------------------------------------
// helpers: offline
// ---------------------------------------------------------------------------

fn v16j_cp() -> ChargePoint {
    ChargePoint::new(ChargePointConfig::default()).unwrap()
}

fn v201_cp() -> ChargePoint {
    ChargePoint::new(ChargePointConfig::for_version(OcppVersion::V201)).unwrap()
}

/// Take the command receiver of a charge point that never connected and return
/// everything queued so far. The receiver is dropped on return, which also
/// models "the consumer is gone" for any later handler call.
async fn drain(cp: &ChargePoint) -> Vec<SecurityCommand> {
    let mut rx = cp
        .command_receiver
        .write()
        .await
        .take()
        .expect("a never-connected CP still owns its command receiver");
    let mut commands = Vec::new();
    while let Ok(command) = rx.try_recv() {
        match command {
            RemoteCommand::V16jSecurity(c) => commands.push(c),
            other => panic!("a security handler queued a foreign command: {other:?}"),
        }
    }
    commands
}

fn call<Req: OcppAction>(req: Req) -> CallMessage {
    CallMessage::new(Req::ACTION_NAME.to_string(), req).unwrap()
}

async fn reply(cp: &ChargePoint, call: CallMessage) -> Message {
    cp.handle_message(Message::Call(call))
        .await
        .unwrap()
        .expect("a CALL is always answered")
}

/// Send `req` to the CP and return its typed CALLRESULT payload.
async fn answer<Req: OcppAction>(cp: &ChargePoint, req: Req) -> Req::Response {
    match reply(cp, call(req)).await {
        Message::CallResult(r) => r.payload_as().unwrap(),
        other => panic!("expected CallResult, got: {other:?}"),
    }
}

/// Send a raw JSON CALL and return its CALLERROR code.
async fn error_code(cp: &ChargePoint, action: &str, payload: Value) -> CallErrorCode {
    match reply(cp, CallMessage::new(action.to_string(), payload).unwrap()).await {
        Message::CallError(e) => e.error_code,
        other => panic!("expected CallError, got: {other:?}"),
    }
}

fn log_request(request_id: i32, location: &str) -> GetLogRequest {
    GetLogRequest {
        log_type: LogType::SecurityLog,
        request_id,
        log: LogParameters {
            remote_location: location.to_string(),
            oldest_timestamp: None,
            latest_timestamp: None,
        },
        retries: None,
        retry_interval: None,
    }
}

fn firmware_request(request_id: i32) -> SignedUpdateFirmwareRequest {
    SignedUpdateFirmwareRequest {
        request_id,
        firmware: FirmwareType {
            location: "https://fw.example.test/fw.bin".to_string(),
            retrieve_date_time: Utc::now(),
            signing_certificate: CERT_A.to_string(),
            install_date_time: None,
            signature: "c2lnbmF0dXJl".to_string(),
        },
        retries: None,
        retry_interval: None,
    }
}

fn trigger(message: MessageTrigger, connector_id: Option<i32>) -> ExtendedTriggerMessageRequest {
    ExtendedTriggerMessageRequest {
        requested_message: message,
        connector_id,
    }
}

async fn install(cp: &ChargePoint, use_: CertificateUse, pem: &str) -> InstallCertificateStatus {
    answer(
        cp,
        InstallCertificateRequest {
            certificate_type: use_,
            certificate: pem.to_string(),
        },
    )
    .await
    .status
}

async fn installed_ids(
    cp: &ChargePoint,
    use_: CertificateUse,
) -> GetInstalledCertificateIdsResponse {
    answer(
        cp,
        GetInstalledCertificateIdsRequest {
            certificate_type: use_,
        },
    )
    .await
}

async fn delete(cp: &ChargePoint, hash: CertificateHashData) -> DeleteCertificateStatus {
    answer(
        cp,
        DeleteCertificateRequest {
            certificate_hash_data: hash,
        },
    )
    .await
    .status
}

async fn set_readonly_key(cp: &ChargePoint, key: &str, value: &str) {
    cp.config_store
        .write()
        .await
        .set_readonly(key, value.to_string());
}

// ---------------------------------------------------------------------------
// helpers: connected (mock CSMS)
// ---------------------------------------------------------------------------

type Captured = UnboundedReceiver<(String, Value)>;

/// A mock CSMS that records every CALL it receives and answers it from `routes`
/// (an action mapped to `None` is left unanswered). Defaults acknowledge every
/// message the security extension and the boot sequence send.
async fn spawn_csms(overrides: &[(&str, Option<Value>)]) -> (std::net::SocketAddr, Captured) {
    let mut routes: HashMap<String, Option<Value>> = [
        (
            "BootNotification",
            json!({"currentTime": "2026-01-01T00:00:00Z", "interval": 3600, "status": "Accepted"}),
        ),
        ("StatusNotification", json!({})),
        ("Heartbeat", json!({"currentTime": "2026-01-01T00:00:00Z"})),
        ("MeterValues", json!({})),
        ("SignCertificate", json!({"status": "Accepted"})),
        ("SecurityEventNotification", json!({})),
        ("LogStatusNotification", json!({})),
        ("SignedFirmwareStatusNotification", json!({})),
    ]
    .into_iter()
    .map(|(action, payload)| (action.to_string(), Some(payload)))
    .collect();
    for (action, payload) in overrides {
        routes.insert((*action).to_string(), payload.clone());
    }

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(frame)) = ws.next().await {
                let tokio_tungstenite::tungstenite::Message::Text(text) = frame else {
                    continue;
                };
                let Ok(Message::Call(call)) = serde_json::from_str::<Message>(&text) else {
                    continue;
                };
                let _ = tx.send((call.action.clone(), call.payload.clone()));
                if let Some(Some(payload)) = routes.get(&call.action) {
                    let result = Message::CallResult(CallResultMessage {
                        message_type: MessageType::CallResult,
                        unique_id: call.unique_id,
                        payload: payload.clone(),
                    });
                    let json = serde_json::to_string(&result).unwrap();
                    let _ = ws
                        .send(tokio_tungstenite::tungstenite::Message::Text(json))
                        .await;
                }
            }
        }
    });
    (addr, rx)
}

async fn connected_cp(
    config: ChargePointConfig,
    overrides: &[(&str, Option<Value>)],
) -> (ChargePoint, Captured) {
    let (addr, rx) = spawn_csms(overrides).await;
    let cp = ChargePoint::new(ChargePointConfig {
        central_system_url: format!("ws://{addr}"),
        ..config
    })
    .unwrap();
    cp.connect().await.unwrap();
    (cp, rx)
}

/// The next CALL of `action`, skipping unrelated ones (boot, status).
async fn next_call(rx: &mut Captured, action: &str) -> Value {
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await {
            Ok(Some((a, payload))) if a == action => return payload,
            Ok(Some(_)) => continue,
            _ => panic!("no {action} CALL arrived"),
        }
    }
}

/// One security-extension CALL rendered as a short, assertable string:
/// `log:Uploading#7`, `fw:Installed#7` (`#-` = no requestId) or
/// `event:FirmwareUpdated`. Other actions render as `None`.
fn render(action: &str, payload: &Value) -> Option<String> {
    let id = payload
        .get("requestId")
        .and_then(Value::as_i64)
        .map_or_else(|| "-".to_string(), |i| i.to_string());
    let text = |key: &str| payload[key].as_str().unwrap_or("?").to_string();
    match action {
        "LogStatusNotification" => Some(format!("log:{}#{id}", text("status"))),
        "SignedFirmwareStatusNotification" => Some(format!("fw:{}#{id}", text("status"))),
        "SecurityEventNotification" => Some(format!("event:{}", text("type"))),
        _ => None,
    }
}

/// Collect the rendered security-extension CALLs, in arrival order, up to and
/// including the first one equal to `last`.
async fn trace_until(rx: &mut Captured, last: &str) -> Vec<String> {
    let mut trace = Vec::new();
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await {
            Ok(Some((action, payload))) => {
                if let Some(line) = render(&action, &payload) {
                    let done = line == last;
                    trace.push(line);
                    if done {
                        return trace;
                    }
                }
            }
            _ => panic!("trace never reached {last:?}; got {trace:?}"),
        }
    }
}

/// `security_event_notification` as a barrier: everything the CP sent before the
/// marker is in the returned trace, which ends with the marker itself.
async fn trace_through_marker(cp: &ChargePoint, rx: &mut Captured) -> Vec<String> {
    cp.security_event_notification("Marker", None)
        .await
        .unwrap();
    trace_until(rx, "event:Marker").await
}

// ---------------------------------------------------------------------------
// pure decisions
// ---------------------------------------------------------------------------

#[test]
fn security_extended_trigger_status_accepts_the_six_plain_messages() {
    for message in [
        MessageTrigger::BootNotification,
        MessageTrigger::Heartbeat,
        MessageTrigger::FirmwareStatusNotification,
        MessageTrigger::LogStatusNotification,
        MessageTrigger::SignChargePointCertificate,
    ] {
        // `connectorId` is ignored for messages that are not connector-specific.
        for connector in [None, Some(0), Some(99)] {
            assert_eq!(
                extended_trigger_status(&message, connector, 2),
                TriggerMessageStatus::Accepted,
                "{message:?} / {connector:?}"
            );
        }
    }
}

#[test]
fn security_extended_trigger_status_checks_the_connector_of_connector_messages() {
    for message in [
        MessageTrigger::StatusNotification,
        MessageTrigger::MeterValues,
    ] {
        assert_eq!(
            extended_trigger_status(&message, None, 2),
            TriggerMessageStatus::Accepted,
            "station-wide"
        );
        for ok in [1, 2] {
            assert_eq!(
                extended_trigger_status(&message, Some(ok), 2),
                TriggerMessageStatus::Accepted
            );
        }
        for bad in [0, 3, -1, i32::MIN, i32::MAX] {
            assert_eq!(
                extended_trigger_status(&message, Some(bad), 2),
                TriggerMessageStatus::Rejected,
                "{message:?} on connector {bad}"
            );
        }
    }
}

#[test]
fn security_extended_trigger_status_diagnostics_is_not_implemented() {
    // Not part of `MessageTriggerEnumType`: reachable only with validation off.
    assert_eq!(
        extended_trigger_status(&MessageTrigger::DiagnosticsStatusNotification, None, 2),
        TriggerMessageStatus::NotImplemented
    );
}

#[test]
fn security_state_detects_a_tls_connection_by_url_scheme() {
    for (url, tls) in [
        ("wss://csms.example.test/ocpp", true),
        ("WSS://csms.example.test", true),
        ("  wss://x", true),
        ("ws://csms.example.test", false),
        ("", false),
        ("wss", false),
    ] {
        assert_eq!(V16jSecurityState::new(url).tls_connection, tls, "{url:?}");
    }
}

#[test]
fn security_log_is_a_rolling_log_of_the_most_recent_events() {
    let state = V16jSecurityState::new("ws://x");
    for i in 0..(SECURITY_LOG_CAPACITY + 3) {
        state.log_event("Event", Some(i.to_string()));
    }
    let log = state.security_log();
    assert_eq!(log.len(), SECURITY_LOG_CAPACITY);
    assert_eq!(
        log[0].tech_info.as_deref(),
        Some("3"),
        "oldest dropped first"
    );
    assert_eq!(
        log.last().unwrap().tech_info.as_deref(),
        Some((SECURITY_LOG_CAPACITY + 2).to_string().as_str())
    );
}

// ---------------------------------------------------------------------------
// version guard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_handlers_are_registered_for_16j_only() {
    // A 1.6J station answers an ExtendedTriggerMessage and a SignedUpdateFirmware...
    let cp = v16j_cp();
    assert_eq!(
        answer(&cp, trigger(MessageTrigger::Heartbeat, None))
            .await
            .status,
        TriggerMessageStatus::Accepted
    );
    assert_eq!(
        answer(&cp, firmware_request(1)).await.status,
        UpdateFirmwareStatus::Accepted
    );

    // ...a 2.0.1 station has no such action at all.
    let cp = v201_cp();
    for (action, payload) in [
        (
            "ExtendedTriggerMessage",
            json!({"requestedMessage": "Heartbeat"}),
        ),
        (
            "SignedUpdateFirmware",
            serde_json::to_value(firmware_request(1)).unwrap(),
        ),
    ] {
        assert_eq!(
            error_code(&cp, action, payload).await,
            CallErrorCode::NotSupported,
            "{action} on a 2.0.1 station"
        );
    }
}

#[tokio::test]
async fn security_send_methods_are_not_supported_on_a_201_station() {
    let cp = v201_cp();
    assert!(matches!(
        cp.sign_certificate().await,
        Err(OcppError::NotSupported { .. })
    ));
    assert!(matches!(
        cp.security_event_notification("StartupOfTheDevice", None)
            .await,
        Err(OcppError::NotSupported { .. })
    ));
    assert!(matches!(
        cp.send_log_status_notification(UploadLogStatus::Idle, None)
            .await,
        Err(OcppError::NotSupported { .. })
    ));
    assert!(matches!(
        cp.send_signed_firmware_status_notification(FirmwareStatus::Idle, None)
            .await,
        Err(OcppError::NotSupported { .. })
    ));
    // The refusal happens before anything is logged or remembered.
    assert!(cp.security_log().is_empty());
    assert_eq!(cp.pending_csr().await, None);
}

// ---------------------------------------------------------------------------
// CertificateSigned
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_certificate_signed_installs_an_accepted_chain() {
    let cp = v16j_cp();
    assert_eq!(cp.charge_point_certificate().await, None);
    let response = answer(
        &cp,
        CertificateSignedRequest {
            certificate_chain: CERT_A.to_string(),
        },
    )
    .await;
    assert_eq!(response.status, CertificateSignedStatus::Accepted);
    assert_eq!(cp.charge_point_certificate().await.as_deref(), Some(CERT_A));
    assert!(drain(&cp).await.is_empty(), "an accept sends nothing");
    assert!(cp.security_log().is_empty());
}

#[tokio::test]
async fn security_certificate_signed_rejects_a_bad_chain_and_raises_the_event() {
    let cp = v16j_cp();
    for (n, bad) in [
        "not a certificate",
        "-----BEGIN CERTIFICATE REQUEST-----\nAAAA\n-----END CERTIFICATE REQUEST-----",
    ]
    .into_iter()
    .enumerate()
    {
        let response = answer(
            &cp,
            CertificateSignedRequest {
                certificate_chain: bad.to_string(),
            },
        )
        .await;
        assert_eq!(
            response.status,
            CertificateSignedStatus::Rejected,
            "{bad:?}"
        );
        assert_eq!(
            cp.charge_point_certificate().await,
            None,
            "A02.FR.07: discarded"
        );
        assert_eq!(cp.security_log().len(), n + 1);
    }
    let commands = drain(&cp).await;
    assert_eq!(commands.len(), 2);
    assert!(
        commands.iter().all(|c| matches!(
            c,
            SecurityCommand::SendSecurityEvent(e)
                if e.event_type == EVENT_INVALID_CHARGE_POINT_CERTIFICATE
        )),
        "got {commands:?}"
    );
}

#[tokio::test]
async fn security_certificate_signed_rejects_a_chain_over_the_configured_size() {
    let cp = v16j_cp();
    set_readonly_key(&cp, "CertificateSignedMaxChainSize", "50").await;
    assert!(CERT_A.len() > 50);
    let response = answer(
        &cp,
        CertificateSignedRequest {
            certificate_chain: CERT_A.to_string(),
        },
    )
    .await;
    assert_eq!(response.status, CertificateSignedStatus::Rejected);
    assert_eq!(cp.charge_point_certificate().await, None);
}

#[tokio::test]
async fn security_certificate_signed_clears_the_pending_csr_only_when_accepted() {
    let cp = v16j_cp();
    cp.v201_pending_csr.record(None).await;
    assert!(cp.pending_csr().await.is_some());

    let rejected = answer(
        &cp,
        CertificateSignedRequest {
            certificate_chain: "junk".to_string(),
        },
    )
    .await;
    assert_eq!(rejected.status, CertificateSignedStatus::Rejected);
    assert!(
        cp.pending_csr().await.is_some(),
        "a rejected chain leaves the CSR outstanding"
    );

    let accepted = answer(
        &cp,
        CertificateSignedRequest {
            certificate_chain: CERT_B.to_string(),
        },
    )
    .await;
    assert_eq!(accepted.status, CertificateSignedStatus::Accepted);
    assert_eq!(cp.pending_csr().await, None, "correlated and cleared");
}

#[tokio::test]
async fn security_certificate_signed_replaces_the_previous_chain() {
    let cp = v16j_cp();
    for chain in [CERT_A, CERT_B] {
        let response = answer(
            &cp,
            CertificateSignedRequest {
                certificate_chain: chain.to_string(),
            },
        )
        .await;
        assert_eq!(response.status, CertificateSignedStatus::Accepted);
    }
    assert_eq!(cp.charge_point_certificate().await.as_deref(), Some(CERT_B));
}

// ---------------------------------------------------------------------------
// InstallCertificate / GetInstalledCertificateIds / DeleteCertificate
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_install_certificate_statuses() {
    let cp = v16j_cp();
    assert_eq!(
        install(&cp, CSRC, CERT_A).await,
        InstallCertificateStatus::Accepted
    );
    assert_eq!(
        install(&cp, CSRC, CERT_A).await,
        InstallCertificateStatus::Accepted,
        "idempotent"
    );
    assert_eq!(
        install(&cp, MRC, "junk").await,
        InstallCertificateStatus::Rejected,
        "not a certificate"
    );
    assert_eq!(
        install(
            &cp,
            MRC,
            "-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----"
        )
        .await,
        InstallCertificateStatus::Failed,
        "armored but empty: M05.FR.04"
    );
    assert_eq!(
        cp.installed_root_certificates(CSRC).await.len(),
        1,
        "only the one distinct certificate is stored"
    );
}

#[tokio::test]
async fn security_install_certificate_honours_the_store_size_key() {
    let cp = v16j_cp();
    set_readonly_key(&cp, "CertificateStoreMaxLength", "1").await;
    assert_eq!(
        install(&cp, MRC, CERT_A).await,
        InstallCertificateStatus::Accepted
    );
    assert_eq!(
        install(&cp, MRC, CERT_B).await,
        InstallCertificateStatus::Rejected,
        "M05.FR.03: the store is full"
    );
}

#[tokio::test]
async fn security_install_certificate_honours_the_additional_root_check_key() {
    let cp = v16j_cp();
    set_readonly_key(&cp, "AdditionalRootCertificateCheck", "true").await;
    assert_eq!(
        install(&cp, CSRC, CERT_A).await,
        InstallCertificateStatus::Accepted
    );
    assert_eq!(
        install(&cp, CSRC, CERT_B).await,
        InstallCertificateStatus::Rejected,
        "a second CSMS root needs a signature the simulator cannot check"
    );
    assert_eq!(
        install(&cp, MRC, CERT_B).await,
        InstallCertificateStatus::Accepted,
        "the check applies to the Central System root only"
    );
}

#[tokio::test]
async fn security_install_certificate_rejects_an_unknown_certificate_type() {
    let cp = v16j_cp();
    assert_eq!(
        error_code(
            &cp,
            "InstallCertificate",
            json!({"certificateType": "V2GRootCertificate", "certificate": CERT_A})
        )
        .await,
        CallErrorCode::FormationViolation
    );
}

#[tokio::test]
async fn security_get_installed_certificate_ids_not_found_then_accepted() {
    let cp = v16j_cp();
    let none = installed_ids(&cp, CSRC).await;
    assert_eq!(none.status, GetInstalledCertificatesStatus::NotFound);
    assert_eq!(none.certificate_hash_data, None);

    install(&cp, CSRC, CERT_A).await;
    install(&cp, CSRC, CERT_B).await;
    install(&cp, MRC, CERT_A).await;

    let csrc = installed_ids(&cp, CSRC).await;
    assert_eq!(csrc.status, GetInstalledCertificatesStatus::Accepted);
    let hashes = csrc.certificate_hash_data.expect("M03.FR.04: the list");
    assert_eq!(hashes.len(), 2);
    assert_ne!(hashes[0], hashes[1]);

    let mrc = installed_ids(&cp, MRC).await.certificate_hash_data.unwrap();
    assert_eq!(mrc.len(), 1, "only the roots of the requested type");
    assert!(!hashes.contains(&mrc[0]), "the hash is scoped to the use");
}

#[tokio::test]
async fn security_get_installed_certificate_ids_uses_the_schema_key() {
    let cp = v16j_cp();
    install(&cp, CSRC, CERT_A).await;
    let message = reply(
        &cp,
        CallMessage::new(
            "GetInstalledCertificateIds".to_string(),
            json!({"certificateType": "CentralSystemRootCertificate"}),
        )
        .unwrap(),
    )
    .await;
    let Message::CallResult(result) = message else {
        panic!("expected CallResult, got: {message:?}");
    };
    assert!(result.payload.get("certificateHashData").is_some());
    assert!(result.payload.get("certificateHashDataChain").is_none());
}

#[tokio::test]
async fn security_delete_certificate_round_trips_the_reported_hash() {
    let cp = v16j_cp();
    install(&cp, CSRC, CERT_A).await;
    install(&cp, CSRC, CERT_B).await;
    let hashes = installed_ids(&cp, CSRC)
        .await
        .certificate_hash_data
        .unwrap();

    assert_eq!(
        delete(&cp, hashes[0].clone()).await,
        DeleteCertificateStatus::Accepted
    );
    assert_eq!(
        delete(&cp, hashes[0].clone()).await,
        DeleteCertificateStatus::NotFound,
        "already gone"
    );
    let left = installed_ids(&cp, CSRC)
        .await
        .certificate_hash_data
        .unwrap();
    assert_eq!(left, vec![hashes[1].clone()]);

    assert_eq!(
        delete(&cp, hashes[1].clone()).await,
        DeleteCertificateStatus::Accepted
    );
    assert_eq!(
        installed_ids(&cp, CSRC).await.status,
        GetInstalledCertificatesStatus::NotFound
    );
}

#[tokio::test]
async fn security_delete_certificate_unknown_hash_is_not_found() {
    let cp = v16j_cp();
    install(&cp, CSRC, CERT_A).await;
    assert_eq!(
        delete(
            &cp,
            certificate_hash_data("CentralSystemRootCertificate", CERT_B)
        )
        .await,
        DeleteCertificateStatus::NotFound
    );
    assert_eq!(cp.installed_root_certificates(CSRC).await.len(), 1);
}

#[tokio::test]
async fn security_delete_certificate_refuses_the_charge_point_certificate() {
    let cp = v16j_cp();
    answer(
        &cp,
        CertificateSignedRequest {
            certificate_chain: CERT_A.to_string(),
        },
    )
    .await;
    assert_eq!(
        delete(&cp, certificate_hash_data(CHARGE_POINT_SCOPE, CERT_A)).await,
        DeleteCertificateStatus::Failed,
        "M04.FR.05"
    );
    assert_eq!(cp.charge_point_certificate().await.as_deref(), Some(CERT_A));
}

#[tokio::test]
async fn security_delete_certificate_keeps_the_last_central_root_on_a_tls_link() {
    let tls = ChargePoint::new(ChargePointConfig {
        central_system_url: "wss://csms.example.test/ocpp".to_string(),
        ..ChargePointConfig::default()
    })
    .unwrap();
    install(&tls, CSRC, CERT_A).await;
    let hash = installed_ids(&tls, CSRC)
        .await
        .certificate_hash_data
        .unwrap()
        .remove(0);
    assert_eq!(
        delete(&tls, hash.clone()).await,
        DeleteCertificateStatus::Failed,
        "M04.FR.06: it validates the live connection"
    );

    // The same delete is fine on a plain ws:// link.
    let plain = v16j_cp();
    install(&plain, CSRC, CERT_A).await;
    assert_eq!(
        delete(&plain, hash).await,
        DeleteCertificateStatus::Accepted
    );
}

#[tokio::test]
async fn security_config_keys_are_seeded_read_only() {
    let cp = v16j_cp();
    let store = cp.config_store.read().await;
    for (key, value) in [
        ("AdditionalRootCertificateCheck", "false"),
        ("CertificateSignedMaxChainSize", "10000"),
        ("CertificateStoreMaxLength", "10"),
    ] {
        assert_eq!(store.get(key).map(String::as_str), Some(value), "{key}");
        assert!(store.is_readonly(key), "{key} is accessibility R");
    }
}

// ---------------------------------------------------------------------------
// ExtendedTriggerMessage (handler)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_extended_trigger_message_queues_each_accepted_message() {
    let cp = v16j_cp();
    let requests = [
        (MessageTrigger::BootNotification, None),
        (MessageTrigger::Heartbeat, None),
        (MessageTrigger::FirmwareStatusNotification, None),
        (MessageTrigger::LogStatusNotification, None),
        (MessageTrigger::SignChargePointCertificate, None),
        (MessageTrigger::StatusNotification, Some(1)),
        (MessageTrigger::MeterValues, Some(2)),
    ];
    for (message, connector) in &requests {
        let response = answer(&cp, trigger(message.clone(), *connector)).await;
        assert_eq!(
            response.status,
            TriggerMessageStatus::Accepted,
            "{message:?}"
        );
    }
    let queued: Vec<(MessageTrigger, Option<i32>)> = drain(&cp)
        .await
        .into_iter()
        .map(|c| match c {
            SecurityCommand::Trigger {
                message,
                connector_id,
            } => (message, connector_id),
            other => panic!("unexpected command {other:?}"),
        })
        .collect();
    assert_eq!(queued, requests.to_vec(), "queued in request order");
}

#[tokio::test]
async fn security_extended_trigger_message_rejects_an_unknown_connector() {
    let cp = v16j_cp();
    for connector in [0, 3, -1] {
        for message in [
            MessageTrigger::StatusNotification,
            MessageTrigger::MeterValues,
        ] {
            assert_eq!(
                answer(&cp, trigger(message, Some(connector))).await.status,
                TriggerMessageStatus::Rejected,
                "connector {connector}"
            );
        }
    }
    assert!(drain(&cp).await.is_empty(), "a rejection queues nothing");
}

#[tokio::test]
async fn security_extended_trigger_message_refuses_a_message_outside_the_schema_enum() {
    // `DiagnosticsStatusNotification` is a plain-TriggerMessage value; the
    // ExtendedTriggerMessage schema does not list it.
    let cp = v16j_cp();
    assert_eq!(
        error_code(
            &cp,
            "ExtendedTriggerMessage",
            json!({"requestedMessage": "DiagnosticsStatusNotification"})
        )
        .await,
        CallErrorCode::FormationViolation
    );
    assert!(drain(&cp).await.is_empty());
}

#[tokio::test]
async fn security_extended_trigger_message_is_rejected_when_the_consumer_is_gone() {
    let cp = v16j_cp();
    drop(drain(&cp).await); // takes and drops the receiver
    assert_eq!(
        answer(&cp, trigger(MessageTrigger::Heartbeat, None))
            .await
            .status,
        TriggerMessageStatus::Rejected,
        "honest Rejected, not accept-and-drop"
    );
}

// ---------------------------------------------------------------------------
// GetLog (handler)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_get_log_accepts_names_the_file_and_queues_the_upload() {
    let cp = v16j_cp();
    let response = answer(&cp, log_request(42, "https://logs.example.test/up")).await;
    assert_eq!(response.status, LogStatus::Accepted);
    assert_eq!(response.filename.as_deref(), Some("security_42.log"));
    assert_eq!(cp.v16j_security.log_uploads.in_flight().await, Some(42));
    let commands = drain(&cp).await;
    assert!(
        matches!(
            commands.as_slice(),
            [SecurityCommand::LogUpload { request_id: 42 }]
        ),
        "got {commands:?}"
    );
}

#[tokio::test]
async fn security_get_log_rejects_an_unusable_location_without_side_effects() {
    let cp = v16j_cp();
    for location in ["file:///etc/passwd", "no-scheme", "ftp://"] {
        let response = answer(&cp, log_request(1, location)).await;
        assert_eq!(response.status, LogStatus::Rejected, "{location}");
        assert_eq!(response.filename, None);
    }
    assert_eq!(cp.v16j_security.log_uploads.in_flight().await, None);
    assert!(drain(&cp).await.is_empty());
}

#[tokio::test]
async fn security_get_log_supersedes_a_running_upload_and_ignores_a_retry() {
    let cp = v16j_cp();
    let url = "sftp://logs.example.test/up";
    assert_eq!(
        answer(&cp, log_request(1, url)).await.status,
        LogStatus::Accepted
    );
    assert_eq!(
        answer(&cp, log_request(1, url)).await.status,
        LogStatus::Accepted,
        "a retry of the same requestId"
    );
    let second = answer(&cp, log_request(2, url)).await;
    assert_eq!(second.status, LogStatus::AcceptedCanceled, "N01.FR.11");
    assert_eq!(second.filename.as_deref(), Some("security_2.log"));
    assert_eq!(cp.v16j_security.log_uploads.in_flight().await, Some(2));

    let ids: Vec<i32> = drain(&cp)
        .await
        .into_iter()
        .map(|c| match c {
            SecurityCommand::LogUpload { request_id } => request_id,
            other => panic!("unexpected command {other:?}"),
        })
        .collect();
    assert_eq!(ids, vec![1, 2], "the retry started no second stream");
}

#[tokio::test]
async fn security_get_log_is_rejected_and_not_left_in_flight_when_the_consumer_is_gone() {
    let cp = v16j_cp();
    drop(drain(&cp).await);
    let response = answer(&cp, log_request(5, "https://logs.example.test/up")).await;
    assert_eq!(response.status, LogStatus::Rejected);
    assert_eq!(response.filename, None);
    assert_eq!(cp.v16j_security.log_uploads.in_flight().await, None);
}

// ---------------------------------------------------------------------------
// SignedUpdateFirmware (handler)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_signed_update_firmware_accepts_and_queues_the_download_phase() {
    let cp = v16j_cp();
    let mut request = firmware_request(7);
    let retrieve = request.firmware.retrieve_date_time;
    request.firmware.install_date_time = Some(retrieve + ChronoDuration::hours(1));
    let response = answer(&cp, request).await;
    assert_eq!(response.status, UpdateFirmwareStatus::Accepted);
    assert_eq!(cp.v16j_security.firmware.in_flight().await, Some(7));

    let commands = drain(&cp).await;
    let [SecurityCommand::SignedFirmware {
        request_id,
        phase,
        plan,
    }] = commands.as_slice()
    else {
        panic!("expected one SignedFirmware command, got {commands:?}");
    };
    assert_eq!((*request_id, *phase), (7, FirmwarePhase::Download));
    assert_eq!(plan.retrieve_at, Some(retrieve));
    assert_eq!(plan.install_at, Some(retrieve + ChronoDuration::hours(1)));
    assert!(plan.has_signature);
    assert!(cp.security_log().is_empty(), "an accept raises no event");
}

#[tokio::test]
async fn security_signed_update_firmware_invalid_certificate_raises_the_event() {
    let cp = v16j_cp();
    let mut request = firmware_request(3);
    request.firmware.signing_certificate = "not a certificate".to_string();
    let response = answer(&cp, request).await;
    assert_eq!(response.status, UpdateFirmwareStatus::InvalidCertificate);
    assert_eq!(cp.v16j_security.firmware.in_flight().await, None);

    let commands = drain(&cp).await;
    assert!(
        matches!(
            commands.as_slice(),
            [SecurityCommand::SendSecurityEvent(e)]
                if e.event_type == EVENT_INVALID_FIRMWARE_SIGNING_CERTIFICATE
        ),
        "only the event, no rollout: {commands:?}"
    );
    assert_eq!(cp.security_log().len(), 1);
}

#[tokio::test]
async fn security_signed_update_firmware_revoked_certificate_raises_the_event() {
    let cp = v16j_cp();
    cp.revoke_firmware_signing_certificate(CERT_A).await;
    let response = answer(&cp, firmware_request(3)).await;
    assert_eq!(response.status, UpdateFirmwareStatus::RevokedCertificate);
    assert_eq!(cp.v16j_security.firmware.in_flight().await, None);

    // A different, un-revoked certificate is still accepted.
    let mut other = firmware_request(4);
    other.firmware.signing_certificate = CERT_B.to_string();
    assert_eq!(
        answer(&cp, other).await.status,
        UpdateFirmwareStatus::Accepted
    );

    let commands = drain(&cp).await;
    assert!(
        matches!(
            commands.as_slice(),
            [
                SecurityCommand::SendSecurityEvent(e),
                SecurityCommand::SignedFirmware { request_id: 4, .. }
            ] if e.event_type == EVENT_INVALID_FIRMWARE_SIGNING_CERTIFICATE
        ),
        "the revoked request raised only the event; got {commands:?}"
    );
}

#[tokio::test]
async fn security_signed_update_firmware_rejects_an_unusable_request() {
    let cp = v16j_cp();
    let mut bad_location = firmware_request(1);
    bad_location.firmware.location = "file:///fw.bin".to_string();
    assert_eq!(
        answer(&cp, bad_location).await.status,
        UpdateFirmwareStatus::Rejected
    );

    let mut backwards = firmware_request(2);
    backwards.firmware.install_date_time =
        Some(backwards.firmware.retrieve_date_time - ChronoDuration::hours(1));
    assert_eq!(
        answer(&cp, backwards).await.status,
        UpdateFirmwareStatus::Rejected
    );

    assert_eq!(cp.v16j_security.firmware.in_flight().await, None);
    assert!(drain(&cp).await.is_empty());
    assert!(cp.security_log().is_empty(), "not a certificate problem");
}

#[tokio::test]
async fn security_signed_update_firmware_supersede_retry_and_uncancellable() {
    let cp = v16j_cp();
    assert_eq!(
        answer(&cp, firmware_request(1)).await.status,
        UpdateFirmwareStatus::Accepted
    );
    assert_eq!(
        answer(&cp, firmware_request(1)).await.status,
        UpdateFirmwareStatus::Accepted,
        "a retry of the running rollout"
    );
    assert_eq!(
        answer(&cp, firmware_request(2)).await.status,
        UpdateFirmwareStatus::AcceptedCanceled,
        "L01.FR.26"
    );
    assert_eq!(cp.v16j_security.firmware.in_flight().await, Some(2));

    // Once installing, the rollout can no longer be cancelled (L01.FR.27).
    assert!(cp.v16j_security.firmware.mark_installing(2).await);
    assert_eq!(
        answer(&cp, firmware_request(3)).await.status,
        UpdateFirmwareStatus::Rejected
    );
    assert_eq!(cp.v16j_security.firmware.in_flight().await, Some(2));

    let ids: Vec<i32> = drain(&cp)
        .await
        .into_iter()
        .map(|c| match c {
            SecurityCommand::SignedFirmware { request_id, .. } => request_id,
            other => panic!("unexpected command {other:?}"),
        })
        .collect();
    assert_eq!(ids, vec![1, 2], "retry and rejection started no stream");
}

#[tokio::test]
async fn security_signed_update_firmware_is_rejected_when_the_consumer_is_gone() {
    let cp = v16j_cp();
    drop(drain(&cp).await);
    assert_eq!(
        answer(&cp, firmware_request(9)).await.status,
        UpdateFirmwareStatus::Rejected
    );
    assert_eq!(cp.v16j_security.firmware.in_flight().await, None);
}

// ---------------------------------------------------------------------------
// CP -> CSMS send methods (connected)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_sign_certificate_sends_a_csr_and_records_it_when_accepted() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    assert_eq!(
        cp.sign_certificate().await.unwrap(),
        GenericStatus::Accepted
    );

    let sent = next_call(&mut rx, "SignCertificate").await;
    let csr = sent["csr"].as_str().expect("csr is a string");
    assert!(
        csr.starts_with("-----BEGIN CERTIFICATE REQUEST-----"),
        "{csr}"
    );
    assert!(
        cp.pending_csr().await.is_some(),
        "awaiting the CertificateSigned"
    );

    // The paired CertificateSigned clears it.
    let accepted = answer(
        &cp,
        CertificateSignedRequest {
            certificate_chain: CERT_A.to_string(),
        },
    )
    .await;
    assert_eq!(accepted.status, CertificateSignedStatus::Accepted);
    assert_eq!(cp.pending_csr().await, None);
}

#[tokio::test]
async fn security_sign_certificate_rejected_by_the_csms_starts_no_wait() {
    let (cp, mut rx) = connected_cp(
        ChargePointConfig::default(),
        &[("SignCertificate", Some(json!({"status": "Rejected"})))],
    )
    .await;
    assert_eq!(
        cp.sign_certificate().await.unwrap(),
        GenericStatus::Rejected
    );
    next_call(&mut rx, "SignCertificate").await;
    assert_eq!(cp.pending_csr().await, None);
}

#[tokio::test]
async fn security_event_notification_sends_and_logs_the_event() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    cp.security_event_notification("StartupOfTheDevice", Some("cold boot".to_string()))
        .await
        .unwrap();
    cp.security_event_notification("SettingSystemTime", None)
        .await
        .unwrap();

    let first = next_call(&mut rx, "SecurityEventNotification").await;
    assert_eq!(first["type"], "StartupOfTheDevice");
    assert_eq!(first["techInfo"], "cold boot");
    assert!(first["timestamp"].as_str().is_some());
    let second = next_call(&mut rx, "SecurityEventNotification").await;
    assert_eq!(second["type"], "SettingSystemTime");
    assert!(second.get("techInfo").is_none(), "absent, not null");

    let log = cp.security_log();
    assert_eq!(
        log.iter()
            .map(|e| e.event_type.as_str())
            .collect::<Vec<_>>(),
        ["StartupOfTheDevice", "SettingSystemTime"],
        "A04.FR.04: oldest first"
    );
    assert_eq!(log[0].tech_info.as_deref(), Some("cold boot"));
}

#[tokio::test]
async fn security_event_notification_is_logged_even_when_it_cannot_be_sent() {
    // Not connected: the CALL fails, but the event stays in the security log.
    let cp = v16j_cp();
    assert!(cp
        .security_event_notification("TamperDetectionActivated", None)
        .await
        .is_err());
    assert_eq!(cp.security_log().len(), 1);

    // An over-long event type is refused by the schema, still logged.
    let (cp, _rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    assert!(cp
        .security_event_notification("x".repeat(51), None)
        .await
        .is_err());
    assert_eq!(cp.security_log().len(), 1);
}

#[tokio::test]
async fn security_send_log_status_notification_carries_the_request_id() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    cp.send_log_status_notification(UploadLogStatus::BadMessage, Some(11))
        .await
        .unwrap();
    cp.send_log_status_notification(UploadLogStatus::Idle, None)
        .await
        .unwrap();

    let first = next_call(&mut rx, "LogStatusNotification").await;
    assert_eq!(first, json!({"status": "BadMessage", "requestId": 11}));
    let idle = next_call(&mut rx, "LogStatusNotification").await;
    assert_eq!(idle, json!({"status": "Idle"}), "N01.FR.12: no requestId");
}

#[tokio::test]
async fn security_send_signed_firmware_status_notification_carries_the_request_id() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    cp.send_signed_firmware_status_notification(FirmwareStatus::InstallRebooting, Some(4))
        .await
        .unwrap();
    cp.send_signed_firmware_status_notification(FirmwareStatus::Idle, None)
        .await
        .unwrap();

    let first = next_call(&mut rx, "SignedFirmwareStatusNotification").await;
    assert_eq!(first, json!({"status": "InstallRebooting", "requestId": 4}));
    let idle = next_call(&mut rx, "SignedFirmwareStatusNotification").await;
    assert_eq!(idle, json!({"status": "Idle"}), "L01.FR.21: no requestId");
}

// ---------------------------------------------------------------------------
// follow-up streams (connected)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_get_log_streams_uploading_then_uploaded_with_the_request_id() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    let response = answer(&cp, log_request(21, "https://logs.example.test/up")).await;
    assert_eq!(response.status, LogStatus::Accepted);

    let trace = trace_until(&mut rx, "log:Uploaded#21").await;
    assert_eq!(trace, ["log:Uploading#21", "log:Uploaded#21"]);
    assert_eq!(cp.v16j_security.log_uploads.in_flight().await, None);
}

#[tokio::test]
async fn security_get_log_stream_reports_an_upload_failure_when_injected() {
    let (cp, mut rx) = connected_cp(
        ChargePointConfig {
            log_upload_should_fail: true,
            ..ChargePointConfig::default()
        },
        &[],
    )
    .await;
    answer(&cp, log_request(22, "ftp://logs.example.test/up")).await;
    assert_eq!(
        trace_until(&mut rx, "log:UploadFailure#22").await,
        ["log:Uploading#22", "log:UploadFailure#22"]
    );
}

#[tokio::test]
async fn security_get_log_superseded_upload_goes_quiet() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    let url = "https://logs.example.test/up";
    answer(&cp, log_request(1, url)).await;
    // The first upload is under way (the consumer sleeps through it)...
    assert_eq!(
        trace_until(&mut rx, "log:Uploading#1").await,
        ["log:Uploading#1"]
    );
    // ...when a newer GetLog supersedes it.
    assert_eq!(
        answer(&cp, log_request(2, url)).await.status,
        LogStatus::AcceptedCanceled
    );
    let rest = trace_until(&mut rx, "log:Uploaded#2").await;
    assert_eq!(
        rest,
        ["log:Uploading#2", "log:Uploaded#2"],
        "no terminal status for the superseded request 1"
    );
}

#[tokio::test]
async fn security_signed_firmware_streams_the_whole_update_in_order() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    assert_eq!(
        answer(&cp, firmware_request(7)).await.status,
        UpdateFirmwareStatus::Accepted
    );
    let trace = trace_until(&mut rx, "event:FirmwareUpdated").await;
    assert_eq!(
        trace,
        [
            "fw:Downloading#7",
            "fw:Downloaded#7",
            "fw:SignatureVerified#7",
            "fw:Installing#7",
            "fw:Installed#7",
            "event:FirmwareUpdated"
        ]
    );
    assert_eq!(cp.v16j_security.firmware.in_flight().await, None);
}

#[tokio::test]
async fn security_signed_firmware_download_failure_ends_the_stream() {
    let (cp, mut rx) = connected_cp(
        ChargePointConfig {
            firmware_update_outcome: FirmwareUpdateOutcome::DownloadFailed,
            ..ChargePointConfig::default()
        },
        &[],
    )
    .await;
    answer(&cp, firmware_request(8)).await;
    assert_eq!(
        trace_until(&mut rx, "fw:DownloadFailed#8").await,
        ["fw:Downloading#8", "fw:DownloadFailed#8"]
    );
    let after = trace_through_marker(&cp, &mut rx).await;
    assert_eq!(
        after,
        ["event:Marker"],
        "nothing follows a failure end state"
    );
    assert_eq!(cp.v16j_security.firmware.in_flight().await, None);
}

#[tokio::test]
async fn security_signed_firmware_installation_failure_raises_no_updated_event() {
    let (cp, mut rx) = connected_cp(
        ChargePointConfig {
            firmware_update_outcome: FirmwareUpdateOutcome::InstallationFailed,
            ..ChargePointConfig::default()
        },
        &[],
    )
    .await;
    answer(&cp, firmware_request(9)).await;
    let trace = trace_until(&mut rx, "fw:InstallationFailed#9").await;
    assert_eq!(
        trace,
        [
            "fw:Downloading#9",
            "fw:Downloaded#9",
            "fw:SignatureVerified#9",
            "fw:Installing#9",
            "fw:InstallationFailed#9"
        ]
    );
    let after = trace_through_marker(&cp, &mut rx).await;
    assert_eq!(
        after,
        ["event:Marker"],
        "no FirmwareUpdated for a failed install"
    );
}

#[tokio::test]
async fn security_signed_firmware_missing_signature_is_invalid_signature_with_an_event() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    let mut request = firmware_request(10);
    request.firmware.signature = String::new();
    assert_eq!(
        answer(&cp, request).await.status,
        UpdateFirmwareStatus::Accepted
    );
    assert_eq!(
        trace_until(&mut rx, "event:InvalidFirmwareSignature").await,
        [
            "fw:Downloading#10",
            "fw:Downloaded#10",
            "fw:InvalidSignature#10",
            "event:InvalidFirmwareSignature"
        ]
    );
    assert_eq!(cp.v16j_security.firmware.in_flight().await, None);
}

#[tokio::test]
async fn security_signed_firmware_invalid_certificate_sends_only_the_event() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    let mut request = firmware_request(11);
    request.firmware.signing_certificate = "junk".to_string();
    assert_eq!(
        answer(&cp, request).await.status,
        UpdateFirmwareStatus::InvalidCertificate
    );
    assert_eq!(
        trace_until(&mut rx, "event:InvalidFirmwareSigningCertificate").await,
        ["event:InvalidFirmwareSigningCertificate"],
        "no status notification: the update never started"
    );
}

#[tokio::test]
async fn security_signed_firmware_schedules_retrieve_and_install_times() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    let now = Utc::now();
    let mut request = firmware_request(12);
    request.firmware.retrieve_date_time = now + ChronoDuration::milliseconds(900);
    request.firmware.install_date_time = Some(now + ChronoDuration::milliseconds(1_800));
    assert_eq!(
        answer(&cp, request).await.status,
        UpdateFirmwareStatus::Accepted
    );

    // L01.FR.13: DownloadScheduled while waiting for retrieveDateTime.
    assert_eq!(
        trace_until(&mut rx, "fw:DownloadScheduled#12").await,
        ["fw:DownloadScheduled#12"]
    );
    // The wait must not block the command consumer: a GetLog accepted now is
    // uploaded before the download even starts.
    answer(&cp, log_request(5, "https://logs.example.test/up")).await;
    assert_eq!(
        trace_until(&mut rx, "log:Uploaded#5").await,
        ["log:Uploading#5", "log:Uploaded#5"]
    );
    assert!(Utc::now() < now + ChronoDuration::milliseconds(900));

    let rest = trace_until(&mut rx, "event:FirmwareUpdated").await;
    assert_eq!(
        rest,
        [
            "fw:Downloading#12",
            "fw:Downloaded#12",
            "fw:SignatureVerified#12",
            "fw:InstallScheduled#12",
            "fw:Installing#12",
            "fw:Installed#12",
            "event:FirmwareUpdated"
        ]
    );
    assert!(
        Utc::now() >= now + ChronoDuration::milliseconds(1_800),
        "installation waited for installDateTime"
    );
}

#[tokio::test]
async fn security_signed_firmware_superseded_rollout_goes_quiet() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    let mut first = firmware_request(1);
    first.firmware.retrieve_date_time = Utc::now() + ChronoDuration::seconds(30);
    assert_eq!(
        answer(&cp, first).await.status,
        UpdateFirmwareStatus::Accepted
    );
    assert_eq!(
        trace_until(&mut rx, "fw:DownloadScheduled#1").await,
        ["fw:DownloadScheduled#1"]
    );

    assert_eq!(
        answer(&cp, firmware_request(2)).await.status,
        UpdateFirmwareStatus::AcceptedCanceled,
        "L01.FR.26"
    );
    let trace = trace_until(&mut rx, "event:FirmwareUpdated").await;
    assert!(
        trace.iter().all(|line| !line.ends_with("#1")),
        "the superseded rollout reports nothing more: {trace:?}"
    );
    assert_eq!(
        trace.last().map(String::as_str),
        Some("event:FirmwareUpdated")
    );
    assert_eq!(cp.v16j_security.firmware.in_flight().await, None);
}

#[tokio::test]
async fn security_stop_cancels_a_postponed_firmware_rollout() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    let mut request = firmware_request(13);
    request.firmware.retrieve_date_time = Utc::now() + ChronoDuration::seconds(60);
    answer(&cp, request).await;
    trace_until(&mut rx, "fw:DownloadScheduled#13").await;
    assert_eq!(cp.v16j_security.firmware.in_flight().await, Some(13));

    cp.stop().await.unwrap();
    assert_eq!(cp.v16j_security.firmware.in_flight().await, None);
}

// ---------------------------------------------------------------------------
// ExtendedTriggerMessage (end to end through the consumer)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_extended_trigger_log_status_reports_idle_without_a_request_id() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    assert_eq!(
        answer(&cp, trigger(MessageTrigger::LogStatusNotification, None))
            .await
            .status,
        TriggerMessageStatus::Accepted
    );
    let sent = next_call(&mut rx, "LogStatusNotification").await;
    assert_eq!(sent, json!({"status": "Idle"}), "N01.FR.12");
}

#[tokio::test]
async fn security_extended_trigger_firmware_status_reports_idle_then_the_last_status() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    answer(
        &cp,
        trigger(MessageTrigger::FirmwareStatusNotification, None),
    )
    .await;
    assert_eq!(
        next_call(&mut rx, "SignedFirmwareStatusNotification").await,
        json!({"status": "Idle"}),
        "L01.FR.21"
    );

    // After a failed update the last status is repeated with its requestId
    // (L01.FR.29); after a successful one it is Idle again (L01.FR.28).
    cp.send_signed_firmware_status_notification(FirmwareStatus::DownloadFailed, Some(6))
        .await
        .unwrap();
    next_call(&mut rx, "SignedFirmwareStatusNotification").await;
    answer(
        &cp,
        trigger(MessageTrigger::FirmwareStatusNotification, None),
    )
    .await;
    assert_eq!(
        next_call(&mut rx, "SignedFirmwareStatusNotification").await,
        json!({"status": "DownloadFailed", "requestId": 6})
    );
    cp.send_signed_firmware_status_notification(FirmwareStatus::Installed, Some(6))
        .await
        .unwrap();
    next_call(&mut rx, "SignedFirmwareStatusNotification").await;
    answer(
        &cp,
        trigger(MessageTrigger::FirmwareStatusNotification, None),
    )
    .await;
    assert_eq!(
        next_call(&mut rx, "SignedFirmwareStatusNotification").await,
        json!({"status": "Idle"})
    );
}

#[tokio::test]
async fn security_extended_trigger_sign_certificate_sends_a_sign_certificate() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    answer(
        &cp,
        trigger(MessageTrigger::SignChargePointCertificate, None),
    )
    .await;
    let sent = next_call(&mut rx, "SignCertificate").await;
    assert!(sent["csr"].as_str().is_some());
}

#[tokio::test]
async fn security_extended_trigger_sends_the_core_messages_it_names() {
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[]).await;
    answer(&cp, trigger(MessageTrigger::BootNotification, None)).await;
    // The first BootNotification came from connect(); the triggered one is the
    // second.
    next_call(&mut rx, "BootNotification").await;
    next_call(&mut rx, "BootNotification").await;

    answer(&cp, trigger(MessageTrigger::Heartbeat, None)).await;
    next_call(&mut rx, "Heartbeat").await;

    answer(&cp, trigger(MessageTrigger::StatusNotification, Some(2))).await;
    loop {
        let status = next_call(&mut rx, "StatusNotification").await;
        if status["connectorId"] == 2 {
            break;
        }
    }
    answer(&cp, trigger(MessageTrigger::MeterValues, Some(1))).await;
    let meter = next_call(&mut rx, "MeterValues").await;
    assert_eq!(meter["connectorId"], 1);
}

#[tokio::test]
async fn security_extended_trigger_handler_does_not_await_the_csms() {
    // The CSMS never answers Heartbeat; the CALLRESULT of the trigger must still
    // come back at once (the triggered CALL runs on the consumer task).
    let (cp, mut rx) = connected_cp(ChargePointConfig::default(), &[("Heartbeat", None)]).await;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        answer(&cp, trigger(MessageTrigger::Heartbeat, None)),
    )
    .await
    .expect("the handler must not wait for the CSMS");
    assert_eq!(response.status, TriggerMessageStatus::Accepted);
    next_call(&mut rx, "Heartbeat").await;
}
