# ocpp-types

The foundation crate of [ocpp-rs](../../README.md): the OCPP-J frame envelope and the data types and
enums of OCPP 1.6J and OCPP 2.0.1. It has no networking and no schema validation; those live in
[`ocpp-messages`](../ocpp-messages) and [`ocpp-transport`](../ocpp-transport).

## What is in it

- **Envelope** (`message`): `CallMessage`, `CallResultMessage`, `CallErrorMessage`, the `Message` enum that
  holds one of them, `RawMessage`, and `recover_inbound_call_error`, which recovers the `unique_id` and an
  error from a CALLERROR frame whose error code is outside the spec set. All of them serialize to and from
  the OCPP-J array form (`[2, id, action, payload]`, `[3, id, payload]`,
  `[4, id, code, description, details]`), dispatching on the MessageTypeId.
- **Errors** (`error`): `OcppError`, `OcppResult<T>`, `CallErrorCode` (the CALLERROR codes of 1.6J and
  2.0.1, including 2.0.1's `RpcFrameworkError` and `MessageTypeNotSupported`, each with a default
  description), and `SchemaKeyword`, which maps a violated JSON-schema keyword to a
  `CallErrorCode`.
- **Common types** (`common`) and **1.6J types** (`v16j`): enums and data types such as `IdTagInfo`,
  `AuthorizationStatus`, `Measurand`, `Reason`, `ChargePointStatus`, `ResetType`, and the 1.6J
  `ConfigurationKey` enum.
- **2.0.1 types** (`v201`): the data types and enums of the 2.0.1 FINAL schemas, including the
  device-model name catalogs.
- **Crate root**: `OcppVersion` (`V16J` displays as `1.6`, `V201` as `2.0.1`; `subprotocol()` and
  `from_subprotocol()` map it to and from `ocpp1.6` / `ocpp2.0.1`), `MessageType`,
  `ConnectorId` (1-based; `ConnectorId::new(0)` is an error) and `TransactionId`.

## Use

```toml
mobilityhub-ocpp-types = { git = "https://github.com/mobilityhub-vn/ocpp-rs", tag = "v1.0.0" }
```

```rust,ignore
use ocpp_types::{CallMessage, ConnectorId, OcppVersion};

assert_eq!(OcppVersion::V201.to_string(), "2.0.1");

let connector = ConnectorId::new(1)?; // 0 is rejected
let call = CallMessage::new("Heartbeat".to_string(), serde_json::json!({}))?;
println!("{call}");
```

Request and response payload structs (`BootNotificationRequest` and so on) are in
[`ocpp-messages`](../ocpp-messages), not here.

## Notes

- 1.6J and 2.0.1 are both always compiled; the crate has no Cargo features.
- The mobility-hub monorepo keeps a copy of `src/{lib,common,error,message,v16j}.rs`. A change to these
  files belongs in the CHANGELOG; see [RELEASING.md](../../RELEASING.md).

Back to the [ocpp-rs README](../../README.md). MIT licensed.
