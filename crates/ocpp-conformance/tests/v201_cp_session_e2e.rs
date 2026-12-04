//! A whole OCPP 2.0.1 session over a real socket: the `ocpp-cp` simulator,
//! configured for 2.0.1, against an [`OcppServer`] built by
//! [`central_system_service_v201`].
//!
//! `v201_cp_boot_e2e.rs` stops at the boot. This suite carries the session on
//! through the flows a 2.0.1 CSMS depends on, with both sides validating every
//! frame against the 2.0.1 schemas:
//!
//! | Test | Flow |
//! |---|---|
//! | [`authorize_and_a_local_transaction`] | `Authorize`, then `TransactionEvent` `Started` and `Ended`, each surfacing at the CSMS as a typed `TransactionEventV201` |
//! | [`a_remote_start_from_the_csms`] | the CSMS sends `RequestStartTransaction`; the station accepts and opens a transaction carrying the `remoteStartId` |
//! | [`a_device_model_round_trip`] | the CSMS writes `TxCtrlr.TxStopPoint` with `SetVariables`, reads it back with `GetVariables`, and the station acts on the new value; a value the station cannot honor is `Rejected` |

use std::net::SocketAddr;
use std::time::Duration;

use ocpp_cp::{ChargePoint, ChargePointConfig};
use ocpp_messages::v16j::RegistrationStatus;
use ocpp_messages::v201::{
    AuthorizeRequest, AuthorizeResponse, GetVariablesRequest, RequestStartTransactionRequest,
    SetVariablesRequest,
};
use ocpp_transport::{
    central_system_service_v201, CentralSystemConfigV201, OcppServer, TransportConfig,
    TransportEvent,
};
use ocpp_types::common::{AuthorizationStatus, Reason};
use ocpp_types::v201::{
    GetVariableStatusEnumType, RequestStartStopStatusEnumType, SetVariableStatusEnumType,
    TransactionEventEnumType, TxStartStopPointEnumType,
};
use ocpp_types::{ConnectorId, OcppVersion};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

/// A 2.0.1 CSMS that also authorizes every token (the stock builder leaves
/// `Authorize` to the host).
async fn start_csms() -> (OcppServer, UnboundedReceiver<TransportEvent>, SocketAddr) {
    let config = {
        let mut cfg = CentralSystemConfigV201::default();
        // A long interval keeps the heartbeat out of the assertions.
        cfg.boot_interval = 3600;
        cfg
    };
    let (mut server, events) =
        central_system_service_v201(config, TransportConfig::default(), |d| {
            d.on(|_req: AuthorizeRequest| async move {
                Ok(serde_json::from_value::<AuthorizeResponse>(
                    json!({ "idTokenInfo": { "status": "Accepted" } }),
                )?)
            });
        });
    server.start("127.0.0.1:0").await.expect("server start");
    let addr = server.local_addr().expect("server address");
    (server, events, addr)
}

async fn connected_station(addr: SocketAddr, id: &str) -> ChargePoint {
    // `for_version` sets the protocol and the offered `ocpp2.0.1` subprotocol.
    let mut config = ChargePointConfig::for_version(OcppVersion::V201);
    config.charge_point_id = id.to_string();
    config.central_system_url = format!("ws://{addr}");
    config.connector_count = 1;
    config.call_timeout = 5;
    config.auto_reconnect = false;
    let cp = ChargePoint::new(config).expect("build the station");
    cp.connect().await.expect("connect and boot");
    assert_eq!(cp.registration_status().await, RegistrationStatus::Accepted);
    cp
}

/// The next typed 2.0.1 transaction event from `cp_id` whose type is `kind`.
async fn next_transaction_event(
    events: &mut UnboundedReceiver<TransportEvent>,
    cp_id: &str,
    kind: TransactionEventEnumType,
) -> Box<ocpp_messages::v201::TransactionEventRequest> {
    timeout(Duration::from_secs(5), async {
        loop {
            if let TransportEvent::TransactionEventV201 {
                cp_id: from,
                request,
            } = events.recv().await.expect("event channel open")
            {
                if from == cp_id && request.event_type == kind {
                    return request;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind:?} TransactionEvent from {cp_id}"))
}

#[tokio::test]
async fn authorize_and_a_local_transaction() {
    let (mut server, mut events, addr) = start_csms().await;
    let cp = connected_station(addr, "CS-TX").await;

    // 2.0.1 Authorize, answered in the 1.6J shape the simulator's API uses.
    let info = cp.authorize("TAG-1").await.expect("authorize");
    assert_eq!(info.status, AuthorizationStatus::Accepted);

    let tx = cp
        .start_transaction(ConnectorId::new(1).unwrap(), "TAG-1", 0)
        .await
        .expect("start a transaction");
    let started =
        next_transaction_event(&mut events, "CS-TX", TransactionEventEnumType::Started).await;
    assert_eq!(started.seq_no, 0, "a transaction's first event is seqNo 0");
    let transaction_id = started.transaction_info.transaction_id.clone();
    assert_eq!(
        started.id_token.as_ref().map(|t| t.id_token.as_str()),
        Some("TAG-1")
    );

    cp.stop_transaction(tx, 1200, Reason::Local)
        .await
        .expect("stop the transaction");
    let ended = next_transaction_event(&mut events, "CS-TX", TransactionEventEnumType::Ended).await;
    assert_eq!(ended.transaction_info.transaction_id, transaction_id);
    assert!(
        ended.seq_no > started.seq_no,
        "seqNo grows within a transaction"
    );

    cp.disconnect().await.expect("disconnect");
    server.stop().await.expect("server stop");
}

#[tokio::test]
async fn a_remote_start_from_the_csms() {
    let (mut server, mut events, addr) = start_csms().await;
    let cp = connected_station(addr, "CS-REMOTE").await;

    let request: RequestStartTransactionRequest = serde_json::from_value(json!({
        "idToken": { "idToken": "TAG-2", "type": "ISO14443" },
        "remoteStartId": 7,
        "evseId": 1
    }))
    .unwrap();
    let response = server
        .call("CS-REMOTE", request)
        .await
        .expect("the station answers RequestStartTransaction");
    assert_eq!(response.status, RequestStartStopStatusEnumType::Accepted);

    let started =
        next_transaction_event(&mut events, "CS-REMOTE", TransactionEventEnumType::Started).await;
    assert_eq!(started.transaction_info.remote_start_id, Some(7));

    cp.disconnect().await.expect("disconnect");
    server.stop().await.expect("server stop");
}

#[tokio::test]
async fn a_device_model_round_trip() {
    let (mut server, _events, addr) = start_csms().await;
    let cp = connected_station(addr, "CS-DM").await;

    let set: SetVariablesRequest = serde_json::from_value(json!({
        "setVariableData": [{
            "component": { "name": "TxCtrlr" },
            "variable": { "name": "TxStopPoint" },
            "attributeValue": "EVConnected,EnergyTransfer"
        }]
    }))
    .unwrap();
    let response = server.call("CS-DM", set).await.expect("SetVariables");
    assert_eq!(
        response.set_variable_result[0].attribute_status,
        SetVariableStatusEnumType::Accepted
    );

    let get: GetVariablesRequest = serde_json::from_value(json!({
        "getVariableData": [{
            "component": { "name": "TxCtrlr" },
            "variable": { "name": "TxStopPoint" }
        }]
    }))
    .unwrap();
    let response = server.call("CS-DM", get).await.expect("GetVariables");
    let result = &response.get_variable_result[0];
    assert_eq!(result.attribute_status, GetVariableStatusEnumType::Accepted);
    assert_eq!(
        result.attribute_value.as_deref(),
        Some("EVConnected,EnergyTransfer")
    );

    // The station acts on what the CSMS wrote.
    let stop_points = cp.tx_stop_points().await;
    assert!(stop_points.contains(&TxStartStopPointEnumType::EnergyTransfer));
    assert!(stop_points.contains(&TxStartStopPointEnumType::EVConnected));

    // A stop point the simulator cannot honor is refused, and nothing changes.
    let set: SetVariablesRequest = serde_json::from_value(json!({
        "setVariableData": [{
            "component": { "name": "TxCtrlr" },
            "variable": { "name": "TxStopPoint" },
            "attributeValue": "DataSigned"
        }]
    }))
    .unwrap();
    let response = server.call("CS-DM", set).await.expect("SetVariables");
    assert_eq!(
        response.set_variable_result[0].attribute_status,
        SetVariableStatusEnumType::Rejected
    );
    assert_eq!(cp.tx_stop_points().await, stop_points);

    cp.disconnect().await.expect("disconnect");
    server.stop().await.expect("server stop");
}
