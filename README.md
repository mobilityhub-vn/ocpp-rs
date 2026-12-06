# ocpp-rs

An implementation of the OCPP-J protocol (OCPP over WebSocket, JSON framing) in Rust, for
**OCPP 1.6J** and **OCPP 2.0.1**.

It gives you typed messages for both versions, JSON-schema validation against the official schemas,
a WebSocket server you can embed in a Charging Station Management System (CSMS), and a Charge Point
simulator that speaks both versions. The server does not store anything or expose an API of its own:
it emits events and answers calls, and your application decides what to persist and how to bill.

Released as `v1.1.0`. See [CHANGELOG.md](CHANGELOG.md).

## Status

| Version | Status | What it covers |
| --- | --- | --- |
| OCPP 1.6J | Supported | All 39 messages (the 28 of the base spec and the 11 of the security extension) with schema validation, CSMS routing and events, and a full Charge Point simulator. Milestones M1 to M6. |
| OCPP 2.0.1 | Supported | All 64 CALL messages and their CALLRESULTs, validated against the 2.0.1 FINAL JSON schemas, CSMS routing, and a Charge Point simulator that speaks 2.0.1. Milestone M7. |
| OCPP 2.0 (before 2.0.1) | Not a target | Superseded by 2.0.1. The reference implementation (mobilityhouse/ocpp) has no 2.0 either. |
| OCPP 2.1 | Not supported yet | Planned for a later release. The API is shaped so it can be added without a breaking release. |
| OCPP-S (SOAP) | Out of scope | |

"Supported" means the message types, enums and payload rules are implemented and exercised by the
[conformance suite](#conformance), and that a CSMS and a Charge Point built from these crates can talk
to each other for that version. It does not mean certified: ocpp-rs has not been through the Open
Charge Alliance's certification program. The limits that matter are listed under
[Known limitations](#known-limitations).

## Crates

All five crates live in this workspace and share one version number.

| Crate | What it is |
| --- | --- |
| [`ocpp-types`](crates/ocpp-types) | The CALL / CALLRESULT / CALLERROR envelope, error codes, and the data types and enums of 1.6J and 2.0.1. |
| [`ocpp-messages`](crates/ocpp-messages) | Typed request and response payloads, JSON-schema validation against the bundled official schemas, the version-generic `ActionDispatcher`, serialization helpers. |
| [`ocpp-transport`](crates/ocpp-transport) | The WebSocket server `OcppServer` and client `WebSocketClient`, OCPP-J subprotocol negotiation (`ocpp1.6`, `ocpp2.0.1`), pending-call correlation, the `TransportEvent` stream, and ready-made CSMS builders. |
| [`ocpp-cp`](crates/ocpp-cp) | A Charge Point simulator for 1.6J and 2.0.1. For testing a CSMS, not for driving real hardware. |
| [`ocpp-conformance`](crates/ocpp-conformance) | The conformance test suite, ported from the mobilityhouse/ocpp reference tests. It contains tests only. |

## Quick start

### Use the crates

The crates are on crates.io from 1.0.1. The packages are named `mobilityhub-ocpp-*`, because the plain
`ocpp-types` name on crates.io belongs to another project; code imports them by their library names,
`ocpp_types`, `ocpp_messages`, `ocpp_transport` and `ocpp_cp`. Use the same version for every ocpp-rs
crate:

```toml
[dependencies]
mobilityhub-ocpp-transport = "1.1"
mobilityhub-ocpp-messages  = "1.1"
mobilityhub-ocpp-types     = "1.1"
```

To follow a tag in git instead, write
`mobilityhub-ocpp-transport = { git = "https://github.com/mobilityhub-vn/ocpp-rs", tag = "v1.1.0" }`
(and the same for the others). 1.0.0 exists only as the git tag `v1.0.0`.

1.1.0 breaks compatibility with 1.0 in a few places: read its
[Breaking changes](CHANGELOG.md#110---2026-12-06) before upgrading.

`wss://` uses `native-tls` (OpenSSL on Linux) by default. For rustls instead, with no system TLS library,
turn the default off. rustls is stricter about the server's certificate
([what changes](CHANGELOG.md#the-rustls-backend-is-stricter)):

```toml
mobilityhub-ocpp-transport = { version = "1.1", default-features = false, features = ["rustls"] }
```

The minimum supported Rust version is 1.88.

### Run the demo CSMS and a simulated Charge Point

Start a CSMS that logs every `TransportEvent` it produces. One listener speaks one OCPP version, `1.6`
or `2.0.1`:

```sh
cargo run -p mobilityhub-ocpp-transport --example csms -- --version 1.6 --listen 127.0.0.1:9000
```

Charge points connect to `ws://127.0.0.1:9000/ocpp/<charge-point-id>`. In another terminal, run the
simulator against it. It connects, boots, authorizes a tag, runs one short transaction and stops it:

```sh
cargo run -p mobilityhub-ocpp-cp --example charge_point -- --url ws://127.0.0.1:9000 --id CP001 --version 1.6
```

For OCPP 2.0.1, start the CSMS with `--version 2.0.1` and the simulator with `--version 2.0.1`.

The same CSMS in Docker (listens on `0.0.0.0:9000`, OCPP 1.6 by default; add `--version 2.0.1` after the
image name to change it):

```sh
docker build -t ocpp-rs-csms .
docker run --rm -p 9000:9000 ocpp-rs-csms
```

Two smaller examples show how a host turns events into records:

```sh
cargo run -p mobilityhub-ocpp-transport --example csms_cdr        # charge detail record from a start/stop pair
cargo run -p mobilityhub-ocpp-transport --example csms_location   # location and EVSE inventory from boot and status events
```

### Embed a CSMS in your application

`central_system_service` builds a ready-to-start `OcppServer` for OCPP 1.6J. `BootNotification`,
`Heartbeat` and `StatusNotification` are answered by default, and every station-initiated notification
or report is acknowledged; everything else (authorization, transactions, your own policy) you register
on the dispatcher. Inbound CALLs, outbound CALLs and the CALLRESULTs you get back are all
schema-validated. `central_system_service_v201` is the 2.0.1 equivalent, and
`central_system_service_dual` serves 1.6J and 2.0.1 stations on one listener, each with the handlers and
schemas of the version it negotiated. A handler registered with `on_with_context` also receives a
`CallContext` naming the station that sent the CALL.

```rust,ignore
use ocpp_messages::v16j::{
    AuthorizeRequest, AuthorizeResponse, StartTransactionRequest, StartTransactionResponse,
    StopTransactionRequest, StopTransactionResponse,
};
use ocpp_transport::{central_system_service, CentralSystemConfig, TransportConfig, TransportEvent};
use ocpp_types::common::{AuthorizationStatus, IdTagInfo};

fn accepted() -> IdTagInfo {
    IdTagInfo { status: AuthorizationStatus::Accepted, parent_id_tag: None, expiry_date: None }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (mut server, mut events) = central_system_service(
        CentralSystemConfig::default(),
        TransportConfig::default(),
        |dispatcher| {
            dispatcher.on(|_req: AuthorizeRequest| async move {
                Ok(AuthorizeResponse { id_tag_info: accepted() })
            });
            dispatcher.on(|_req: StartTransactionRequest| async move {
                // Assign your own transaction id here.
                Ok(StartTransactionResponse { id_tag_info: accepted(), transaction_id: 1 })
            });
            dispatcher.on(|_req: StopTransactionRequest| async move {
                Ok(StopTransactionResponse { id_tag_info: None })
            });
        },
    );

    server.start("0.0.0.0:9000").await?;

    while let Some(event) = events.recv().await {
        match event {
            TransportEvent::BootNotification { cp_id, vendor, model, .. } => {
                println!("{cp_id} booted: {vendor} {model}");
            }
            TransportEvent::TransactionStarted { cp_id, transaction_id, .. } => {
                println!("{cp_id} started transaction {transaction_id}");
            }
            TransportEvent::TransactionStopped { cp_id, transaction_id, meter_stop, .. } => {
                println!("{cp_id} stopped transaction {transaction_id} at {meter_stop} Wh");
            }
            _ => {}
        }
    }
    Ok(())
}
```

From the same `server` you can send commands to a connected charge point, for example
`server.reset(cp_id, ResetType::Soft).await` or the generic, validated `server.call(cp_id, request)`.
The named helpers are for 1.6J stations; send a 2.0.1 station its `ocpp_messages::v201` requests with
`call()`.

The typed events for boot, status, meter values and transactions are produced for both versions:
`BootNotification`, `StatusNotification`, `MeterValues`, `TransactionStarted` and `TransactionStopped`
for 1.6J stations, and `BootNotificationV201`, `StatusNotificationV201`, `MeterValuesV201` and
`TransactionEventV201` (each with the whole request) for 2.0.1 stations. `TransportEvent` is
`#[non_exhaustive]`, so keep a `_ => {}` arm.

The configuration structs are `#[non_exhaustive]` too: start from `default()` and set the fields you
need, for example `let mut config = TransportConfig::default(); config.call_timeout = 10;`.

## What the library does for you

Checked in the code:

- Both directions of a CALL are schema-validated by the batteries-included builders: the inbound CALL
  before dispatch, the outbound CALLRESULT before it is sent, and, on the CSMS-initiated `call()` path,
  the outbound CALL and the inbound CALLRESULT. The simulator validates by default
  (`ChargePointConfig::validate_payloads`).
- Inbound text frames larger than `TransportConfig::max_message_size` (64 KiB by default) close the
  session.
- The handshake takes the charge point id from the path `/ocpp/<id>`, trims it, and answers HTTP 400
  for an empty id, an id longer than 48 characters, or when the station offers no subprotocol the
  server accepts (`TransportConfig::sub_protocols`; an invalid token such as `ocpp2.0` is refused).
- A CSMS-initiated CALL waits at most `TransportConfig::call_timeout` (30 s by default). A timed-out
  call removes its pending entry, and calls still in flight when a connection closes or the server
  stops are failed rather than left hanging.
- A reconnecting charge point does not evict its own new session when the old one is torn down.
- Frames are OCPP-J arrays in both directions. A malformed CALL that still carries a message id is
  answered with the CALLERROR its version names (`RpcFrameworkError` or `MessageTypeNotSupported` on
  2.0.1, `FormationViolation` or `GenericError` on 1.6J).

What it does not do is listed next.

## Known limitations

- **No TLS termination and no HTTP Basic Auth in the server.** `OcppServer` accepts plain `ws://`. OCPP
  security profiles 1 to 3 must be handled by a reverse proxy in front of it. The client connects to
  `wss://` URLs with the system's root certificates, through `native-tls` or, as a feature, rustls. It
  presents no client certificate and sends no HTTP Basic Auth.
- **No persistence, metrics endpoint or HTTP API.** The host consumes `TransportEvent`s and stores or
  observes them itself. Logging goes through `tracing`; install a subscriber in your application.
- **No rate limiting, backpressure or graceful drain.** `OcppServer::stop` aborts the serve task.
  Internal queues are unbounded `mpsc` channels, so `TransportConfig::message_buffer_size` is reserved
  and not read. `connection_timeout` bounds only the client's connect, and `enable_compression` has no
  effect (permessage-deflate is not negotiated).
- **Cargo features choose only the TLS backend** (`native-tls`, `rustls` or none). Both OCPP versions, the
  client and the server are always compiled.
- **Idle eviction is opt-in.** The server does not close quiet stations by itself. Call
  `OcppServer::cleanup_idle_connections` periodically to close stations that sent no frame for twice
  `TransportConfig::keep_alive_interval`; set that interval to at least half the heartbeat interval you
  hand out, or a healthy station is closed between two heartbeats.
- **No automatic reconnect in the simulator.** `auto_reconnect`, `connection_retry_interval` and
  `max_connection_retries` are present in `ChargePointConfig` but nothing reads them yet. Call
  `connect()` again yourself.
- **No PKI in the simulator's security extension.** The 1.6J security extension (certificates,
  `GetLog`, `SignedUpdateFirmware`, `ExtendedTriggerMessage`) and its 2.0.1 counterparts judge a
  certificate by its PEM armor and size; certificate chains, validity periods and firmware signatures are
  not verified, and certificate hashes are placeholders. Security events raised while the link is down
  are logged, not queued.
- **Fixed connect path.** The server route is `/ocpp/<charge-point-id>`; a reverse proxy has to map to
  that path.
- **2.0.1 transaction start and stop points.** The simulator acts on every `TxStartPoint` and `TxStopPoint`
  member except `DataSigned`, which it cannot model (it has no signed meter value to react to):
  `ChargePoint::new` returns a configuration error for a `tx_start_points` or `tx_stop_points` list that
  names it, and `SetVariables` answers `Rejected`. The sets live in the device model as `TxCtrlr.TxStartPoint`
  and `TxCtrlr.TxStopPoint` (read-write `MemberList`s): the configuration seeds them, and a CSMS reads and
  changes them with `GetVariables` and `SetVariables`. There is no EV, contactor or parking sensor, so the
  events that start and end a transaction are injected by the driver (`plug_in_cable`, `unplug_cable`,
  `power_path_closed`, `power_path_opened`, `energy_transfer_started`, `energy_transfer_stopped`,
  `ev_detected`, `ev_departed`, `transition_charging_state`, `deauthorize`). The `EnergyTransfer` and
  `PowerPathClosed` stop points act on the charging state: the power path is closed in `Charging` and
  `SuspendedEV`, energy flows in `Charging`, and the transaction ends when a change of state ends the
  condition. The default start set is `[Authorized]` and the default stop set is empty: a transaction ends
  only through an explicit `stop_transaction` (or a command that calls it).
- **2.0.1 monitoring base.** `SetMonitoringBase` stores the selected base, but the simulator models only
  monitors installed by the CSMS, so the stored base changes nothing. `HardWiredOnly` is answered
  `NotSupported`.
- **Flat simulator topology.** The simulator maps `evseId` to `connectorId` one to one, with exactly one
  connector per EVSE.
- **Floating-point round trip.** `serde_json` can change a long-mantissa `f64` by one unit in the last
  place across a decode and re-encode (issue #411). Integers and short decimals round-trip exactly. In
  OCPP 1.6J meter values are strings on the wire and are not affected; in 2.0.1 `sampledValue.value` is
  a JSON number. This is accepted and documented; `serde_json`'s `arbitrary_precision` is not used.
- **chrono in the public API.** Timestamps are `chrono::DateTime<Utc>` (re-exported as
  `ocpp_types::DateTime` and `ocpp_types::Utc`). RustSec lists `chrono` as unmaintained
  (RUSTSEC-2026-0543): an informational advisory, with no known vulnerability. Moving to another time
  crate changes public types, so it waits for a major version; `cargo audit` in CI reports the warning
  without failing.

## Conformance

The `ocpp-conformance` crate holds the test suite. Most of it is ported from the Python reference
implementation, [mobilityhouse/ocpp](https://github.com/mobilityhouse/ocpp), test by test, with the
Python test named in each file's header. It covers:

- the frame envelope: pack and unpack, CALLERROR codes and their default descriptions, property-based
  decode and round-trip sweeps;
- schema validation for 1.6J and 2.0.1, including the mapping from a violated schema keyword to a
  CALLERROR code;
- wire spellings of every enum and of the acronym-heavy field names, and the 2.0.1 data types;
- routing: `@on` and `@after` handlers, unrouted actions (`NotImplemented` vs `NotSupported`),
  per-route validation opt-out, independence of route maps across dispatchers;
- the connect path and the Charge Point connection lifecycle;
- end-to-end sessions between a real `OcppServer` and a real `ChargePoint` over a loopback WebSocket:
  boot, heartbeat, authorize, transactions, metering, remote commands, reservations, smart charging,
  local list, firmware, diagnostics, `TriggerMessage`, and the 2.0.1 boot handshake and routing.

Run it with:

```sh
cargo test -p ocpp-conformance
```

CI also runs the whole workspace (`cargo test --workspace --all-features`); see
[CONTRIBUTING.md](CONTRIBUTING.md).

## Milestones

- [x] **M0**: Bootstrap and CI. A five-crate workspace and a CI pipeline (format, lint, tests, coverage, docs, MSRV, dependency audit, conformance).
- [x] **M1**: Framing and envelopes for 1.6J. CALL / CALLRESULT / CALLERROR types, all 39 1.6J messages, pending-call correlation, JSON-schema validation of payloads.
- [x] **M2**: Minimal CSMS. `OcppServer`, the handshake, a task per charge point, `DispatchHandler`, default handlers.
- [x] **M3**: Transactions. `Authorize`, `StartTransaction`, `StopTransaction` and `MeterValues`, with CSMS events for them.
- [x] **M4**: Charge Point simulator. Connector state machine, boot and heartbeat, status notifications, transactions, periodic metering, authorization cache. (The original plan's scenario scripts, jitter and reconnect storm were not built.)
- [x] **M5**: Commands and control. `Reset`, remote start and stop, configuration, `TriggerMessage`, `UnlockConnector`, `ClearCache`, reservations, smart charging, local authorization list, firmware, diagnostics, `DataTransfer`, as CSMS helpers on `OcppServer` and handlers in the simulator.
- [x] **M6**: Hardening. Message size limit, handshake validation, pending-call cleanup, validation in both directions. (The original plan's rate limits and graceful drain were not built; see [Known limitations](#known-limitations).)
- [x] **M7**: OCPP 2.0.1. All 64 CALL messages ported, validated against the 2.0.1 FINAL schemas, routed by the CSMS, and spoken by the simulator.

  Message coverage by family:

  - [x] **Provisioning and core**: BootNotification, Heartbeat, StatusNotification, SetNetworkProfile, GetBaseReport, GetReport, NotifyReport, Reset, TriggerMessage, DataTransfer
  - [x] **Availability and connector**: ChangeAvailability, UnlockConnector
  - [x] **Device model (variables and monitoring)**: GetVariables, SetVariables, SetVariableMonitoring, ClearVariableMonitoring, SetMonitoringBase, SetMonitoringLevel, GetMonitoringReport, NotifyMonitoringReport, NotifyEvent
  - [x] **Authorization and local list**: Authorize (including the ISO 15118 certificate path), ClearCache, GetLocalListVersion, SendLocalList
  - [x] **Transactions and metering**: TransactionEvent (including `meterValue`), MeterValues, RequestStartTransaction, RequestStopTransaction, GetTransactionStatus, CostUpdated
  - [x] **Smart charging**: SetChargingProfile, GetChargingProfiles, ReportChargingProfiles, ClearChargingProfile, GetCompositeSchedule, NotifyChargingLimit, ClearedChargingLimit, NotifyEVChargingSchedule, NotifyEVChargingNeeds
  - [x] **Reservation**: ReserveNow, CancelReservation, ReservationStatusUpdate
  - [x] **Display messages**: SetDisplayMessage, GetDisplayMessages, ClearDisplayMessage, NotifyDisplayMessages
  - [x] **Firmware**: UpdateFirmware, FirmwareStatusNotification, PublishFirmware, PublishFirmwareStatusNotification, UnpublishFirmware
  - [x] **Certificates and security (ISO 15118 / PKI)**: CertificateSigned, SignCertificate, InstallCertificate, DeleteCertificate, GetInstalledCertificateIds, GetCertificateStatus, Get15118EVCertificate, SecurityEventNotification
  - [x] **Diagnostics and logging**: GetLog, LogStatusNotification
  - [x] **Customer information**: CustomerInformation, NotifyCustomerInformation

  Wiring: 2.0.1 CALLs go through the version-generic dispatcher against `SchemaValidator::v201()` (#259); the CSMS handshake negotiates `ocpp2.0.1` (#338); a batteries-included 2.0.1 CSMS builder exists (#343); the simulator speaks 2.0.1 (#256, M7 slices in #419 to #600). Completed in 1.0.0: every `TxStartPoint` and `TxStopPoint` member the simulator can model (all but `DataSigned`, which it refuses), the `TxCtrlr.TxStartPoint` and `TxCtrlr.TxStopPoint` device-model variables, and the 2.0.1 `Authorize` from `ChargePoint::authorize` (with `authorize_v201` for the full answer).
- [x] **M8**: Conformance and docs. The conformance suite, the supported-version matrix (this README and [CONTRIBUTING.md](CONTRIBUTING.md)), runnable examples, a Dockerfile for the demo CSMS, and the release documents.

## Minimum supported Rust version

Rust 1.88. CI checks the workspace on 1.88.0, and runs lint and the documentation build on a pinned
1.99.0 toolchain so that a new stable release cannot turn `main` red by adding a lint.

## More

- [CHANGELOG.md](CHANGELOG.md): what is in each release.
- [CONTRIBUTING.md](CONTRIBUTING.md): supported versions, development setup, the checks CI runs.
- [SECURITY.md](SECURITY.md): how to report a vulnerability.
- [RELEASING.md](RELEASING.md): how a release is made.

## License

MIT. See [LICENSE](LICENSE).
