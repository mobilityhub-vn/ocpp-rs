# ocpp-transport

The WebSocket layer of [ocpp-rs](../../README.md): a CSMS server, a client, OCPP-J subprotocol negotiation,
and ready-made CSMS builders. It builds on [`ocpp-types`](../ocpp-types) and
[`ocpp-messages`](../ocpp-messages).

## What is in it

- **`OcppServer`** (`server`): `new(config, handler)` returns the server and a
  `mpsc::UnboundedReceiver<TransportEvent>`; `start("addr:port")` binds and serves in the background;
  `stop()`; `local_addr()`, `connected_cp_ids()`, `is_cp_connected(id)`. Charge points connect to
  `ws://<host>/ocpp/<charge-point-id>`.
- **Wire format**: frames are OCPP-J arrays (`[2, id, action, payload]`, `[3, id, payload]`,
  `[4, id, code, description, details]`). A malformed CALL that still carries a message id is answered with
  a CALLERROR: `RpcFrameworkError` or `MessageTypeNotSupported` on 2.0.1, `FormationViolation` or
  `GenericError` on 1.6J.
- **CSMS-initiated calls**: `OcppServer::call(cp_id, request)` sends any typed request, 1.6J or 2.0.1, and
  awaits the typed response, bounded by `TransportConfig::call_timeout`. `with_validator` attaches a schema
  validator per OCPP version; `call()` validates the request and the response with the one for the
  station's negotiated version. Helpers for the common 1.6J commands: `reset`, `remote_start_transaction`,
  `remote_stop_transaction`, `unlock_connector`, `get_configuration`, `change_configuration`,
  `trigger_message`, `clear_cache`, `reserve_now`, `set_charging_profile` and more. They refuse a 2.0.1
  station with `NotSupported`; send it the `ocpp_messages::v201` request with `call()`.
- **Builders**: `central_system_service` (1.6J) and `central_system_service_v201` (2.0.1) return a ready
  server that accepts only its own subprotocol, with validators attached, a closure to register your own
  handlers, and default handlers: boot, heartbeat and status, plus an acknowledgement for every
  station-initiated notification or report, and `DataTransfer` answered `UnknownVendorId`. `Authorize`,
  certificate signing and the 1.6J transaction messages are left to you. `central_system_service_dual`
  serves both versions on one listener. The pieces are public: `central_system_dispatcher`,
  `central_system_server`, `central_system_handler_v201`, `register_default_handlers`.
- **Station identity in handlers**: register with `ActionDispatcher::on_with_context` (or
  `after_with_context`) to receive a `CallContext` with the charge point id, connection id and OCPP
  version beside the request. A custom `MessageHandler` gets the same through `handle_message_from` and
  its `MessageContext`.
- **`DispatchHandler`**: adapts an `ActionDispatcher` to the `MessageHandler` trait the server needs.
  **`VersionRouter`** sends each station's CALLs to the handler for its negotiated version.
- **`TransportEvent`** (non-exhaustive): `Connected` (with the charge point id, OCPP version and peer
  address), `Disconnected`, `MessageReceived`; typed events for 1.6J stations (`BootNotification`,
  `StatusNotification`, `MeterValues`, `TransactionStarted`, `TransactionStopped`) and for 2.0.1 stations
  (`BootNotificationV201`, `StatusNotificationV201`, `MeterValuesV201`, `TransactionEventV201`, each with
  the whole request). A typed event is sent only after the handler accepted the CALL.
- **Client**: `WebSocketClient::new(url, config, handler)` connects and runs the send and receive tasks;
  `PendingCallMap` correlates calls with responses. `ocpp-cp` is its main user. The server has to select
  one of the offered subprotocols. A `wss://` URL uses the TLS backend the crate was built with: see
  "TLS backend" below.
- **`TransportConfig`**: `max_message_size`, `call_timeout`, `sub_protocols` (default both `ocpp1.6` and
  `ocpp2.0.1`), and others. `message_buffer_size` and `enable_compression` are reserved and have no effect.

## Use

```toml
mobilityhub-ocpp-transport = "1.1"
```

### TLS backend

| Features | `wss://` uses |
| --- | --- |
| default (`native-tls`) | the platform's TLS library and trust store (OpenSSL on Linux) |
| `default-features = false, features = ["rustls"]` | rustls with `ring`, the platform's root certificates |
| `default-features = false` | nothing: only `ws://` connects |

With both features on, `native-tls` is used, and a `wss://` connect logs the backend. rustls refuses some
servers `native-tls` accepts ([what changes](../../CHANGELOG.md#the-rustls-backend-is-stricter)). A
certificate that names the server only in its commonName is refused by rustls, and by OpenSSL from 4.1.

```rust,ignore
use ocpp_transport::{central_system_service, CentralSystemConfig, TransportConfig, TransportEvent};

let (mut server, mut events) =
    central_system_service(CentralSystemConfig::default(), TransportConfig::default(), |_dispatcher| {
        // register Authorize, StartTransaction, ... here
    });
server.start("127.0.0.1:9000").await?;

while let Some(event) = events.recv().await {
    if let TransportEvent::TransactionStopped { cp_id, transaction_id, .. } = event {
        println!("{cp_id} finished transaction {transaction_id}");
    }
}
```

One listener for both versions:

```rust,ignore
use ocpp_transport::{central_system_service_dual, CentralSystemConfig, CentralSystemConfigV201};

let (mut server, mut events) = central_system_service_dual(
    CentralSystemConfig::default(),
    |v16| { /* 1.6J handlers */ },
    CentralSystemConfigV201::default(),
    |v201| { /* 2.0.1 handlers */ },
    TransportConfig::default(),
);
```

Examples (`cargo run -p mobilityhub-ocpp-transport --example <name>`): `csms` (demo CSMS, `--version 1.6|2.0.1`,
`--listen ADDR`), `csms_cdr`, `csms_location`.

## Not included

No TLS termination and no HTTP Basic Auth on the server (use a reverse proxy), no persistence, no rate
limiting, and no graceful drain. See [Known limitations](../../README.md#known-limitations).

Back to the [ocpp-rs README](../../README.md). MIT licensed.
