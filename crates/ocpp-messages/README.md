# ocpp-messages

Typed OCPP payloads, JSON-schema validation and message routing for [ocpp-rs](../../README.md). It builds
on [`ocpp-types`](../ocpp-types).

## What is in it

- **Payloads**: every request and response struct as a type that implements `OcppAction` (an
  `ACTION_NAME` constant and an associated `Response` type).
  - `v16j`: all 39 OCPP 1.6J messages (28 base, 11 security extension), for example
    `v16j::BootNotificationRequest` and `v16j::StartTransactionResponse`.
  - `v201`: all 64 OCPP 2.0.1 messages, for example `v201::BootNotificationRequest` and
    `v201::TransactionEventRequest`.
- **Schema validation**: `SchemaValidator::v16j()` and `SchemaValidator::v201()` hold the official JSON
  schemas bundled in `schemas/v16j` and `schemas/v201`. `validate_call(action, &payload)` and
  `validate_call_result(action, &payload)` return an `OcppError::SchemaViolation` whose keyword maps to a
  CALLERROR code. Build one validator and share it in an `Arc`.
- **`ActionDispatcher`**: routes an inbound `CallMessage` to a typed handler. `on` registers the handler,
  `on_with_context` one that also receives a `CallContext` (the charge point id, connection id and OCPP
  version, filled in by `ocpp-transport`'s server),
  `after` and its variants (`after_with_id`, `after_with_response`, `after_with_id_and_response`) register
  hooks that run after it (`after_with_context` with the `CallContext`), `on_skip_validation` opts one
  route out of validation, and `dispatch(&call)` (or `dispatch_with_context`) returns the serialized
  CALLRESULT payload. With a validator attached (`with_validator`) it validates the
  inbound CALL and the outgoing response. An action nobody registered is answered `NotImplemented` or
  `NotSupported`, as the reference does.
- **Helpers**: `utils::create_call`, `utils::create_call_with_id`, `ConfigurationValidator` (configuration
  keys and values for 1.6J), `serialization` (`MessageSerializer`: encode and decode OCPP-J text with a
  per-version size limit and typed errors; timestamp formatting).

## Use

```toml
mobilityhub-ocpp-messages = { git = "https://github.com/mobilityhub-vn/ocpp-rs", tag = "v1.0.0" }
```

```rust,ignore
use std::sync::Arc;
use ocpp_messages::v16j::{HeartbeatRequest, HeartbeatResponse};
use ocpp_messages::{ActionDispatcher, CallMessage, SchemaValidator};

let mut dispatcher = ActionDispatcher::new().with_validator(Arc::new(SchemaValidator::v16j()));
dispatcher.on(|_req: HeartbeatRequest| async move {
    Ok(HeartbeatResponse { current_time: chrono::Utc::now() })
});

let call = CallMessage::new("Heartbeat".to_string(), serde_json::json!({}))?;
let response_payload = dispatcher.dispatch(&call).await?; // {"currentTime": "..."}
```

## Notes

- A validator targets one version (`SchemaValidator::for_version`, `ocpp_version()`). Attach
  `SchemaValidator::v201()` for a 2.0.1 dispatcher; the dispatcher then reports `2.0.1` in its
  `NotSupported` causes. To serve both versions, use one dispatcher per version behind
  `ocpp-transport`'s `VersionRouter`.
- 1.6J schemas are JSON Schema draft-04 and 2.0.1 schemas are draft-06; the validator detects the draft per
  schema.
- The crate has no Cargo features. Both versions are always compiled.
- The mobility-hub monorepo keeps a copy of `src/v16j.rs` and `src/validation.rs`; see
  [RELEASING.md](../../RELEASING.md).

Back to the [ocpp-rs README](../../README.md). MIT licensed.
