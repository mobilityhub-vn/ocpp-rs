//! One CSMS listener for OCPP 1.6J and 2.0.1 stations, over real sockets.
//!
//! Pins the 1.0 server contract that a station is served in the version it
//! negotiated:
//!
//! - `central_system_service_dual` answers each station with the handler set
//!   and schemas of its own version, though both versions use the same action
//!   names (`BootNotification`, `Heartbeat`, ...);
//! - handlers registered with `on_with_context` learn which charge point sent
//!   the CALL and in which version;
//! - `Connected` carries the charge point id, the version and the peer address;
//! - typed events come in the station's version (`BootNotification` for 1.6J,
//!   `BootNotificationV201` / `TransactionEventV201` for 2.0.1);
//! - `OcppServer::call` validates an outbound command with the schemas of the
//!   addressed station's version;
//! - a single-version server refuses a station of the other version in the
//!   handshake instead of misreading its messages;
//! - frames are OCPP-J arrays, so a station from another vendor is understood,
//!   and a malformed CALL is answered with the CALLERROR its version names.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use ocpp_messages::v16j::{AuthorizeRequest, AuthorizeResponse};
use ocpp_messages::{CallContext, Message};
use ocpp_transport::{
    central_system_service, central_system_service_dual, CentralSystemConfig,
    CentralSystemConfigV201, OcppServer, TransportConfig, TransportEvent,
};
use ocpp_types::common::{AuthorizationStatus, IdTagInfo};
use ocpp_types::{OcppError, OcppVersion};
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{timeout, Duration};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message as WsMsg},
    MaybeTlsStream, WebSocketStream,
};

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(addr: SocketAddr, cp_id: &str, offer: &str) -> Ws {
    let mut req = format!("ws://{addr}/ocpp/{cp_id}")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("sec-websocket-protocol", offer.parse().unwrap());
    let (ws, resp) = connect_async(req).await.expect("handshake");
    assert_eq!(
        resp.headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok()),
        Some(offer)
    );
    ws
}

/// Send a CALL and return the reply frame as JSON.
async fn call(ws: &mut Ws, action: &str, payload: Value) -> Value {
    let call = Message::call(action.to_string(), payload).unwrap();
    ws.send(WsMsg::Text(serde_json::to_string(&call).unwrap().into()))
        .await
        .unwrap();
    let frame = timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("reply in time")
        .expect("stream open")
        .expect("ws ok");
    match frame {
        WsMsg::Text(text) => serde_json::from_str(&text).unwrap(),
        other => panic!("expected a text frame, got {other:?}"),
    }
}

/// Collect events until `pred` matches one, or fail after 2 s.
async fn wait_for(
    events: &mut UnboundedReceiver<TransportEvent>,
    mut pred: impl FnMut(&TransportEvent) -> bool,
) -> TransportEvent {
    timeout(Duration::from_secs(2), async {
        loop {
            let event = events.recv().await.expect("event channel open");
            if pred(&event) {
                return event;
            }
        }
    })
    .await
    .expect("expected event in time")
}

fn v16_boot() -> Value {
    json!({ "chargePointVendor": "ACME", "chargePointModel": "AC-22" })
}

fn v201_boot() -> Value {
    json!({
        "chargingStation": { "vendorName": "ACME", "model": "DC-150" },
        "reason": "PowerUp"
    })
}

/// A dual listener whose 1.6J `Authorize` records which station asked.
async fn dual_server(
    seen: Arc<Mutex<Vec<CallContext>>>,
) -> (OcppServer, UnboundedReceiver<TransportEvent>, SocketAddr) {
    let (mut server, events) = central_system_service_dual(
        CentralSystemConfig::default(),
        move |v16| {
            v16.on_with_context(move |req: AuthorizeRequest, ctx: CallContext| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(ctx.clone());
                    // Answer per station: only CP-A may charge with this tag.
                    let status = if ctx.charge_point_id.as_deref() == Some("CP-A")
                        && req.id_tag == "TAG-1"
                    {
                        AuthorizationStatus::Accepted
                    } else {
                        AuthorizationStatus::Invalid
                    };
                    Ok(AuthorizeResponse {
                        id_tag_info: IdTagInfo {
                            status,
                            parent_id_tag: None,
                            expiry_date: None,
                        },
                    })
                }
            });
        },
        CentralSystemConfigV201::default(),
        |_| {},
        TransportConfig::default(),
    );
    server.start("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    (server, events, addr)
}

#[tokio::test]
async fn one_listener_serves_each_station_in_its_own_version() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (mut server, mut events, addr) = dual_server(Arc::clone(&seen)).await;

    let mut v16 = connect(addr, "CP-A", "ocpp1.6").await;
    let connected = wait_for(&mut events, |e| {
        matches!(e, TransportEvent::Connected { .. })
    })
    .await;
    match connected {
        TransportEvent::Connected {
            charge_point_id,
            ocpp_version,
            remote_addr,
            ..
        } => {
            assert_eq!(charge_point_id.as_deref(), Some("CP-A"));
            assert_eq!(ocpp_version, Some(OcppVersion::V16J));
            assert!(remote_addr.starts_with("127.0.0.1:"), "{remote_addr}");
        }
        other => panic!("{other:?}"),
    }

    let mut v201 = connect(addr, "CS-B", "ocpp2.0.1").await;

    // The same action name, each answered in its own version: the 1.6J reply
    // has no `statusInfo`-era fields to check, so check what each schema needs.
    let reply = call(&mut v16, "BootNotification", v16_boot()).await;
    assert_eq!(reply[0], 3, "CALLRESULT: {reply}");
    assert_eq!(reply[2]["status"], "Accepted");
    let reply = call(&mut v201, "BootNotification", v201_boot()).await;
    assert_eq!(reply[0], 3, "CALLRESULT: {reply}");
    assert_eq!(reply[2]["status"], "Accepted");

    // A 1.6J payload from the 2.0.1 station is refused by the 2.0.1 schemas.
    let reply = call(&mut v201, "BootNotification", v16_boot()).await;
    assert_eq!(reply[0], 4, "CALLERROR: {reply}");

    // Typed events in each station's version.
    wait_for(&mut events, |e| {
        matches!(e, TransportEvent::BootNotification { cp_id, model, .. }
            if cp_id == "CP-A" && model == "AC-22")
    })
    .await;
    wait_for(&mut events, |e| {
        matches!(e, TransportEvent::BootNotificationV201 { cp_id, request }
            if cp_id == "CS-B" && request.charging_station.model == "DC-150")
    })
    .await;

    // A 2.0.1 transaction event surfaces typed, with the whole request.
    let reply = call(
        &mut v201,
        "TransactionEvent",
        json!({
            "eventType": "Started",
            "timestamp": "2026-12-04T10:00:00Z",
            "triggerReason": "Authorized",
            "seqNo": 0,
            "transactionInfo": { "transactionId": "tx-1", "chargingState": "Charging" },
            "idToken": { "idToken": "TAG-1", "type": "ISO14443" },
            "evse": { "id": 1, "connectorId": 1 }
        }),
    )
    .await;
    assert_eq!(reply[0], 3, "CALLRESULT: {reply}");
    wait_for(&mut events, |e| {
        matches!(e, TransportEvent::TransactionEventV201 { cp_id, request }
            if cp_id == "CS-B" && request.transaction_info.transaction_id == "tx-1"
                && request.seq_no == 0)
    })
    .await;

    // The handler knows who asked, and answers per station.
    let reply = call(&mut v16, "Authorize", json!({ "idTag": "TAG-1" })).await;
    assert_eq!(reply[2]["idTagInfo"]["status"], "Accepted");
    {
        let seen = seen.lock().unwrap();
        let ctx = seen.last().expect("handler ran");
        assert_eq!(ctx.charge_point_id.as_deref(), Some("CP-A"));
        assert_eq!(ctx.ocpp_version, Some(OcppVersion::V16J));
        assert!(ctx.connection_id.is_some());
    }
    let mut other = connect(addr, "CP-C", "ocpp1.6").await;
    let reply = call(&mut other, "Authorize", json!({ "idTag": "TAG-1" })).await;
    assert_eq!(reply[2]["idTagInfo"]["status"], "Invalid");

    server.stop().await.unwrap();
}

/// Send raw text and return the reply frame as JSON, or `None` if nothing came
/// back within 300 ms.
async fn send_raw(ws: &mut Ws, text: &str) -> Option<Value> {
    ws.send(WsMsg::Text(text.to_string().into())).await.unwrap();
    match timeout(Duration::from_millis(300), ws.next()).await {
        Ok(Some(Ok(WsMsg::Text(text)))) => Some(serde_json::from_str(&text).unwrap()),
        Ok(other) => panic!("expected a text frame, got {other:?}"),
        Err(_) => None,
    }
}

#[tokio::test]
async fn frames_written_by_another_implementation_are_understood() {
    let (mut server, _events, addr) = dual_server(Arc::new(Mutex::new(Vec::new()))).await;

    // The OCPP-J 1.6 specification's own BootNotification example, with its
    // whitespace, as a station from another vendor sends it.
    let mut v16 = connect(addr, "CP-SPEC", "ocpp1.6").await;
    let reply = send_raw(
        &mut v16,
        r#"[2, "19223201", "BootNotification", {"chargePointVendor": "VendorX", "chargePointModel": "SingleSocketCharger"}]"#,
    )
    .await
    .expect("a reply");
    assert_eq!(reply[0], 3, "{reply}");
    assert_eq!(reply[1], "19223201", "{reply}");
    assert_eq!(reply[2]["status"], "Accepted", "{reply}");

    // A CALL of the wrong shape is answered, not dropped: 1.6J's closest code.
    let reply = send_raw(&mut v16, r#"[2, "m-1", "Heartbeat"]"#)
        .await
        .expect("a CALLERROR");
    assert_eq!(reply[0], 4, "{reply}");
    assert_eq!(reply[1], "m-1");
    assert_eq!(reply[2], "FormationViolation");

    // 2.0.1 names its own codes for the same two faults.
    let mut v201 = connect(addr, "CS-SPEC", "ocpp2.0.1").await;
    let reply = send_raw(&mut v201, r#"[2, "m-2", 42, {}]"#)
        .await
        .expect("a CALLERROR");
    assert_eq!(reply[2], "RpcFrameworkError", "{reply}");
    let reply = send_raw(&mut v201, r#"[7, "m-3", "Heartbeat", {}]"#)
        .await
        .expect("a CALLERROR");
    assert_eq!(reply[2], "MessageTypeNotSupported", "{reply}");

    // A payload its schema refuses is a format violation, spelled the way each
    // version spells it.
    let reply = send_raw(&mut v16, r#"[2, "m-5", "Heartbeat", {"extra": 1}]"#)
        .await
        .expect("a CALLERROR");
    assert_eq!(reply[2], "FormationViolation", "{reply}");
    let reply = send_raw(&mut v201, r#"[2, "m-6", "Heartbeat", {"extra": 1}]"#)
        .await
        .expect("a CALLERROR");
    assert_eq!(reply[2], "FormatViolation", "{reply}");

    // A malformed response is never answered (that would loop), nor is text
    // with no MessageId to answer to. The session stays up.
    assert!(send_raw(&mut v201, r#"[3, "m-4"]"#).await.is_none());
    assert!(send_raw(&mut v201, r#"{"not": "ocpp"}"#).await.is_none());
    let reply = call(&mut v201, "Heartbeat", json!({})).await;
    assert_eq!(reply[0], 3, "{reply}");

    server.stop().await.unwrap();
}

#[tokio::test]
async fn outbound_calls_are_validated_with_the_stations_version() {
    let (mut server, _events, addr) = dual_server(Arc::new(Mutex::new(Vec::new()))).await;
    let _v201 = connect(addr, "CS-B", "ocpp2.0.1").await;
    // Wait until the session is registered.
    timeout(Duration::from_secs(2), async {
        while !server.is_cp_connected("CS-B") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // A 1.6J command to a 2.0.1 station: 2.0.1 has no `RemoteStartTransaction`,
    // so its schemas refuse it before anything goes on the wire.
    let err = server
        .call(
            "CS-B",
            ocpp_messages::v16j::RemoteStartTransactionRequest {
                connector_id: Some(1),
                id_tag: "TAG-1".into(),
                charging_profile: None,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, OcppError::NotSupported { .. }),
        "expected NotSupported, got {err:?}"
    );

    // The 1.6J helpers refuse a 2.0.1 station outright, even for a command
    // whose name 2.0.1 kept with another shape (`Reset`).
    let err = server
        .reset("CS-B", ocpp_types::v16j::ResetType::Hard)
        .await
        .unwrap_err();
    match err {
        OcppError::NotSupported { feature } => {
            assert!(feature.contains("2.0.1"), "{feature}")
        }
        other => panic!("expected NotSupported, got {other:?}"),
    }

    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_single_version_server_refuses_the_other_version_in_the_handshake() {
    // The default TransportConfig lists both subprotocols; the 1.6J builder
    // narrows it to its own.
    let (mut server, _events) = central_system_service(
        CentralSystemConfig::default(),
        TransportConfig::default(),
        |_| {},
    );
    server.start("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();

    let mut req = format!("ws://{addr}/ocpp/CS-201")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("sec-websocket-protocol", "ocpp2.0.1".parse().unwrap());
    assert!(
        connect_async(req).await.is_err(),
        "a 1.6J server must not accept a 2.0.1-only station"
    );

    // A station offering both gets the server's version.
    let _ws = connect(addr, "CP-BOTH-OK", "ocpp1.6").await;
    let mut req = format!("ws://{addr}/ocpp/CP-BOTH")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "sec-websocket-protocol",
        "ocpp2.0.1, ocpp1.6".parse().unwrap(),
    );
    let (_ws, resp) = connect_async(req).await.unwrap();
    assert_eq!(
        resp.headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok()),
        Some("ocpp1.6")
    );

    server.stop().await.unwrap();
}

#[tokio::test]
async fn a_malformed_call_result_fails_the_call_at_once() {
    let (server, _events, addr) = dual_server(Arc::new(Mutex::new(Vec::new()))).await;
    let mut station = connect(addr, "CP-BAD", "ocpp1.6").await;
    timeout(Duration::from_secs(2), async {
        while !server.is_cp_connected("CP-BAD") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // The station answers the server's command with a CALLRESULT that has no
    // payload. The call must fail now, not after `call_timeout` (30 s).
    let answer = async {
        let Some(Ok(WsMsg::Text(text))) = station.next().await else {
            panic!("expected the server's CALL");
        };
        let frame: Value = serde_json::from_str(&text).unwrap();
        let reply = json!([3, frame[1]]).to_string();
        station.send(WsMsg::Text(reply.into())).await.unwrap();
        station
    };
    let call = timeout(Duration::from_secs(5), server.clear_cache("CP-BAD"));
    let (result, _station) = tokio::join!(call, answer);
    let err = result
        .expect("the call fails before its timeout")
        .unwrap_err();
    assert!(
        matches!(err, OcppError::ProtocolViolation { .. }),
        "expected ProtocolViolation, got {err:?}"
    );
}
