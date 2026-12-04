# ocpp-transport

The WebSocket layer of [ocpp-rs](../../README.md): a CSMS server, a client, OCPP-J subprotocol negotiation,
and ready-made CSMS builders. It builds on [`ocpp-types`](../ocpp-types) and
[`ocpp-messages`](../ocpp-messages).

## What is in it

- **`OcppServer`** (`server`): `new(config, handler)` returns the server and a
  `mpsc::UnboundedReceiver<TransportEvent>`; `start("addr:port")` binds and serves in the background;
  `stop()`; `local_addr()`, `connected_cp_ids()`, `is_cp_connected(id)`. Charge points connect to
  `ws://<host>/ocpp/<charge-point-id>`.
- **CSMS-initiated calls**: `OcppServer::call(cp_id, request)` sends any typed request and awaits the typed
  response, bounded by `TransportConfig::call_timeout`. Helpers for the common 1.6J commands:
  `reset`, `remote_start_transaction`, `remote_stop_transaction`, `unlock_connector`, `get_configuration`,
  `change_configuration`, `trigger_message`, `clear_cache`, `reserve_now`, `set_charging_profile` and more.
  `with_validator` makes `call()` schema-validate the request and the response.
- **Builders**: `central_system_service` and `central_system_service_v201` return a ready server with the
  default boot and heartbeat handlers and validators attached, and a closure to register your own handlers.
  The pieces are public: `central_system_dispatcher`, `central_system_server`,
  `central_system_handler_v201`, `register_default_handlers`.
- **`DispatchHandler`**: adapts an `ActionDispatcher` to the `MessageHandler` trait the server needs.
- **`TransportEvent`**: `Connected`, `Disconnected`, `MessageReceived`, and for 1.6J stations
  `BootNotification`, `StatusNotification`, `MeterValues`, `TransactionStarted`, `TransactionStopped`.
- **Client**: `WebSocketClient::new(url, config, handler)` connects and runs the send and receive tasks;
  `PendingCallMap` correlates calls with responses. `ocpp-cp` is its main user.
- **`TransportConfig`**: `max_message_size`, `call_timeout`, `sub_protocols` (default both `ocpp1.6` and
  `ocpp2.0.1`), and others. `message_buffer_size` and `enable_compression` are reserved and have no effect.

## Use

```toml
ocpp-transport = { git = "https://github.com/mobilityhub-vn/ocpp-rs", tag = "v1.0.0" }
```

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

Examples (`cargo run -p ocpp-transport --example <name>`): `csms` (demo CSMS, `--version 1.6|2.0.1`,
`--listen ADDR`), `csms_cdr`, `csms_location`.

## Not included

No TLS termination and no HTTP Basic Auth on the server (use a reverse proxy), no persistence, no rate
limiting, and no graceful drain. See [Known limitations](../../README.md#known-limitations).

Back to the [ocpp-rs README](../../README.md). MIT licensed.
