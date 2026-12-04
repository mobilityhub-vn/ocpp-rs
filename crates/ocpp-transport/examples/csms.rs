//! A runnable demo CSMS (Central System) for OCPP 1.6J or 2.0.1.
//!
//! Starts an [`OcppServer`](ocpp_transport::server::OcppServer) on one address
//! for one OCPP version, answers the messages a charge point sends during a
//! normal session, and prints every [`TransportEvent`] it sees. Charge points
//! connect to `ws://<listen>/ocpp/<charge-point-id>`.
//!
//! ```text
//! cargo run -p mobilityhub-ocpp-transport --example csms -- --version 1.6 --listen 127.0.0.1:9000
//! cargo run -p mobilityhub-ocpp-transport --example csms -- --version 2.0.1 --listen 127.0.0.1:9001
//! ```
//!
//! Then point the simulator at it:
//!
//! ```text
//! cargo run -p mobilityhub-ocpp-cp --example charge_point -- --url ws://127.0.0.1:9000 --id CP001 --version 1.6
//! ```
//!
//! What it answers:
//!
//! | OCPP 1.6J | OCPP 2.0.1 |
//! |---|---|
//! | `BootNotification` (Accepted), `Heartbeat`, `StatusNotification` | `BootNotification` (Accepted), `Heartbeat`, `StatusNotification`, `TransactionEvent` |
//! | `Authorize` (every tag Accepted) | `Authorize` (every token Accepted) |
//! | `StartTransaction` (new id, Accepted), `StopTransaction`, `MeterValues` | |
//!
//! It is a demo: it accepts every token and keeps nothing. A real CSMS embeds the
//! library the same way and decides authorization, persists the events and sends
//! commands with `OcppServer::call`. Stop it with Ctrl-C.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use ocpp_messages::v16j::{
    AuthorizeRequest, AuthorizeResponse, MeterValuesRequest, MeterValuesResponse,
    StartTransactionRequest, StartTransactionResponse, StopTransactionRequest,
    StopTransactionResponse,
};
use ocpp_messages::{ActionDispatcher, Message};
use ocpp_transport::{
    central_system_service, central_system_service_v201, CentralSystemConfig,
    CentralSystemConfigV201, TransportConfig, TransportEvent,
};
use ocpp_types::common::{AuthorizationStatus, IdTagInfo};
use ocpp_types::v201::{AuthorizationStatusEnumType, IdTokenInfoType};

/// The OCPP version this listener speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    V16,
    V201,
}

struct Args {
    version: Version,
    listen: String,
    heartbeat_interval: i32,
}

fn usage() -> ! {
    eprintln!(
        "usage: csms [--version 1.6|2.0.1] [--listen ADDR] [--heartbeat SECONDS]\n\
         defaults: --version 1.6 --listen 127.0.0.1:9000 --heartbeat 300"
    );
    std::process::exit(2);
}

fn parse_args() -> Args {
    let mut args = Args {
        version: Version::V16,
        listen: "127.0.0.1:9000".to_string(),
        heartbeat_interval: 300,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().unwrap_or_else(|| usage());
        match flag.as_str() {
            "--version" => {
                args.version = match value().as_str() {
                    "1.6" | "1.6J" | "ocpp1.6" => Version::V16,
                    "2.0.1" | "ocpp2.0.1" => Version::V201,
                    _ => usage(),
                }
            }
            "--listen" => args.listen = value(),
            "--heartbeat" => args.heartbeat_interval = value().parse().unwrap_or_else(|_| usage()),
            "-h" | "--help" => usage(),
            _ => usage(),
        }
    }
    args
}

/// 1.6J handlers for the transaction messages the built-in boot-time set
/// leaves to the host: accept every tag and hand out increasing transaction ids.
fn register_v16_session_handlers(dispatcher: &mut ActionDispatcher) {
    let accepted = || IdTagInfo {
        status: AuthorizationStatus::Accepted,
        parent_id_tag: None,
        expiry_date: None,
    };
    let next_transaction_id = Arc::new(AtomicI32::new(1));

    dispatcher.on(move |_req: AuthorizeRequest| async move {
        Ok(AuthorizeResponse {
            id_tag_info: accepted(),
        })
    });
    dispatcher.on(move |_req: StartTransactionRequest| {
        let transaction_id = next_transaction_id.fetch_add(1, Ordering::SeqCst);
        async move {
            Ok(StartTransactionResponse {
                id_tag_info: accepted(),
                transaction_id,
            })
        }
    });
    dispatcher.on(move |_req: StopTransactionRequest| async move {
        Ok(StopTransactionResponse {
            id_tag_info: Some(accepted()),
        })
    });
    dispatcher.on(|_req: MeterValuesRequest| async move { Ok(MeterValuesResponse {}) });
}

/// 2.0.1 `Authorize`: accept every token. `TransactionEvent` is answered by the
/// built-in 2.0.1 handler set.
fn register_v201_session_handlers(dispatcher: &mut ActionDispatcher) {
    dispatcher.on(|_req: ocpp_messages::v201::AuthorizeRequest| async move {
        Ok(ocpp_messages::v201::AuthorizeResponse {
            id_token_info: IdTokenInfoType {
                status: AuthorizationStatusEnumType::Accepted,
                cache_expiry_date_time: None,
                charging_priority: None,
                language1: None,
                evse_id: None,
                language2: None,
                group_id_token: None,
                personal_message: None,
                custom_data: None,
            },
            certificate_status: None,
            custom_data: None,
        })
    });
}

fn print_event(event: &TransportEvent) {
    match event {
        TransportEvent::Connected {
            connection_id,
            remote_addr,
            charge_point_id,
            ocpp_version,
        } => println!(
            "connected     {connection_id}: {} from {remote_addr} (OCPP {})",
            charge_point_id.as_deref().unwrap_or("?"),
            ocpp_version.map_or_else(|| "?".to_string(), |v| v.to_string())
        ),
        TransportEvent::Disconnected {
            connection_id,
            reason,
        } => println!("disconnected  {connection_id}: {reason}"),
        TransportEvent::MessageReceived {
            connection_id,
            message,
        } => match message {
            // 2.0.1 stations surface only through these raw frames (the typed
            // events below are decoded from 1.6J payloads), so name the action
            // and, for a TransactionEvent, its eventType.
            Message::Call(call) => {
                let event_type = call
                    .payload
                    .get("eventType")
                    .and_then(|v| v.as_str())
                    .map(|t| format!(" ({t})"))
                    .unwrap_or_default();
                println!(
                    "received      {connection_id}: {}{event_type}",
                    call.action
                )
            }
            Message::CallResult(result) => println!(
                "received      {connection_id}: CALLRESULT for {}",
                result.unique_id
            ),
            Message::CallError(error) => println!(
                "received      {connection_id}: CALLERROR for {}",
                error.unique_id
            ),
            other => println!("received      {connection_id}: {other}"),
        },
        TransportEvent::BootNotification {
            cp_id,
            vendor,
            model,
            ..
        } => println!("boot          {cp_id}: {vendor} {model}"),
        TransportEvent::StatusNotification {
            cp_id,
            connector_id,
            status,
        } => println!("status        {cp_id} connector {connector_id}: {status:?}"),
        TransportEvent::TransactionStarted {
            cp_id,
            connector_id,
            id_tag,
            meter_start,
            transaction_id,
            ..
        } => println!(
            "tx started    {cp_id} connector {connector_id}: id {transaction_id}, tag {id_tag}, meter {meter_start} Wh"
        ),
        TransportEvent::TransactionStopped {
            cp_id,
            transaction_id,
            meter_stop,
            reason,
            ..
        } => println!(
            "tx stopped    {cp_id}: id {transaction_id}, meter {meter_stop} Wh, reason {reason:?}"
        ),
        TransportEvent::MeterValues {
            cp_id,
            connector_id,
            transaction_id,
            meter_values,
        } => println!(
            "meter values  {cp_id} connector {connector_id} (tx {transaction_id:?}): {} sample(s)",
            meter_values.len()
        ),
        TransportEvent::TransactionEventV201 { cp_id, request } => println!(
            "tx event      {cp_id}: {:?} #{} on transaction {} ({:?})",
            request.event_type,
            request.seq_no,
            request.transaction_info.transaction_id,
            request.trigger_reason
        ),
        TransportEvent::BootNotificationV201 { cp_id, request } => println!(
            "boot          {cp_id}: {} {}",
            request.charging_station.vendor_name, request.charging_station.model
        ),
        TransportEvent::StatusNotificationV201 { cp_id, request } => println!(
            "status        {cp_id} evse {} connector {}: {:?}",
            request.evse_id, request.connector_id, request.connector_status
        ),
        // `TransportEvent` is non-exhaustive: later releases may add events.
        _ => {}
    }
}

#[tokio::main]
async fn main() {
    let args = parse_args();

    // One handler per version, so the listener accepts only the subprotocol its
    // handler speaks.
    let (subprotocol, label) = match args.version {
        Version::V16 => ("ocpp1.6", "OCPP 1.6J"),
        Version::V201 => ("ocpp2.0.1", "OCPP 2.0.1"),
    };
    // The config structs are `#[non_exhaustive]`: start from the defaults and
    // set the fields you need.
    let mut transport = TransportConfig::default();
    transport.sub_protocols = vec![subprotocol.to_string()];

    let (mut server, mut events) = match args.version {
        Version::V16 => {
            let mut config = CentralSystemConfig::default();
            config.boot_interval = args.heartbeat_interval;
            central_system_service(config, transport, register_v16_session_handlers)
        }
        Version::V201 => {
            let mut config = CentralSystemConfigV201::default();
            config.boot_interval = args.heartbeat_interval;
            central_system_service_v201(config, transport, register_v201_session_handlers)
        }
    };

    if let Err(e) = server.start(&args.listen).await {
        eprintln!("cannot listen on {}: {e}", args.listen);
        std::process::exit(1);
    }
    println!(
        "{label} CSMS listening on ws://{}/ocpp/<charge-point-id> (Ctrl-C to stop)",
        args.listen
    );

    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => print_event(&event),
                None => break,
            },
            _ = tokio::signal::ctrl_c() => {
                println!("stopping");
                break;
            }
        }
    }
    if let Err(e) = server.stop().await {
        eprintln!("stop failed: {e}");
    }
}
