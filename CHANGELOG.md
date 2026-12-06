# Changelog

All notable changes to ocpp-rs are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

All five crates (`ocpp-types`, `ocpp-messages`, `ocpp-transport`, `ocpp-cp`, `ocpp-conformance`) share
one version number. Numbers like `#259` are GitHub issue or pull request numbers in
[mobilityhub-vn/ocpp-rs](https://github.com/mobilityhub-vn/ocpp-rs).

## [Unreleased]

## [1.1.0] - 2026-12-06

The client's WebSocket stack moves to `tokio-tungstenite` and `tungstenite` 0.30, and `wss://` gains a
second TLS backend: **rustls**, as a Cargo feature. `native-tls` (OpenSSL on Linux) stays the default.

### Breaking changes

This minor release breaks compatibility on purpose, an exception to Semantic Versioning, made while 1.0
had only just been published.

A `"1.0"` requirement picks up 1.1.0 at the next `cargo update`. To stay on the previous release, pin
every ocpp-rs crate to it, including the ones you use only through another:

```toml
mobilityhub-ocpp-types     = "=1.0.1"
mobilityhub-ocpp-messages  = "=1.0.1"
mobilityhub-ocpp-transport = "=1.0.1"
mobilityhub-ocpp-cp        = "=1.0.1"
```

#### Public types (`ocpp-transport`)

These now name types of `tokio-tungstenite` and `tungstenite` 0.30 (was 0.20) and `http` 1 (was 0.2).
The public API of `ocpp-cp` names none of them.

- `websocket::WebSocketConnection::new` takes the 0.30 `WebSocketStream<S>`.
- `websocket::WebSocketConnection::into_inner` returns the 0.30 `WebSocketStream<S>`. Its `Message`
  carries `Utf8Bytes` (text) and `Bytes` (binary, ping, pong) instead of `String` and `Vec<u8>`.
- `websocket::client::connect` returns `WebSocketConnection<MaybeTlsStream<TcpStream>>` with the 0.30
  `MaybeTlsStream`.
- `websocket::server::validate_handshake_request` takes an `http` 1 `Request<()>`.
- `impl From<tungstenite::Error> for TransportError` converts the 0.30 error.

#### WebSocket handshake

- The client (`ChargePoint`, `WebSocketClient`, `websocket::client::connect`) refuses a server whose
  answer selects none of the subprotocols it offered, or one it did not offer. `connect` fails with
  `TransportError::ProtocolError`; 1.0 accepted such an answer. OCPP-J tells a Central System that agrees
  to none of them to answer without `Sec-WebSocket-Protocol` and close. A CSMS, or a test double, that
  never sends the header can no longer be used.
- `websocket::server::accept_connection` now selects the first of `TransportConfig::sub_protocols` that
  the client offered, and records it in `connection_info().sub_protocol`. It also refuses a malformed
  `Sec-WebSocket-Key`.
- Each client connection, and each one from `accept_connection`, allocates a 128 KiB read buffer
  (tungstenite's default).

#### Cargo features

`ocpp-transport` and `ocpp-cp` now have features. A dependency written with `default-features = false`
gets no TLS backend, and its `wss://` connects fail with `TransportError::TlsError`.

### Added

- `ocpp-transport` and `ocpp-cp` features:
  - `native-tls` (default): the platform's TLS library and trust store, as in 1.0.
  - `rustls`: rustls 0.23 with the `ring` provider. No system TLS library.
  - neither: no TLS; only `ws://` connects.
- With both on, `native-tls` is used, so that a dependency turning `rustls` on does not change what an
  application already does. To use rustls, turn the default off on every ocpp-rs crate that has it:

  ```toml
  mobilityhub-ocpp-transport = { version = "1.1", default-features = false, features = ["rustls"] }
  ```

- A `wss://` connect logs which backend it uses.
- Integration tests of `wss://` against a local TLS server, and a CI job that builds and tests the
  rustls-only client and the client with no TLS.

### The rustls backend is stricter

Moving from the default to `rustls` can cut a charge point off from its CSMS. Check the server first.

- TLS 1.2 and 1.3 only.
- ECDHE key exchange only (X25519, secp256r1, secp384r1), with AEAD cipher suites only (AES-GCM,
  ChaCha20-Poly1305). A server that offers only RSA key exchange, finite-field Diffie-Hellman or CBC
  suites cannot be reached. There is no post-quantum key exchange.
- The server's name must be in the certificate's subjectAltName, as a DNS name or an IP address. The
  commonName is not read.
- The server certificate must be X.509 v3 and must not be a CA certificate (so a self-signed certificate
  marked `CA:TRUE` cannot serve as the server's own). An extended key usage, when present, must include
  server authentication.
- Signatures must be RSA (keys of 2048 to 8192 bits), ECDSA on P-256 or P-384, or Ed25519, with a SHA-2
  hash where one applies: no SHA-1 and no P-521.
- The server must send its intermediate certificates; none are fetched.
- Roots come from the operating system's store. If `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, only the
  certificates they name are trusted, on every platform. A connect that finds no usable root fails.
- OpenSSL's configuration does not apply.
- A refused certificate and other failures rustls reports are `TransportError::TlsError`, with rustls's
  messages.
- Building `ring` needs a C compiler.
- The client hands the `ring` provider to rustls itself: an application installs nothing, and a provider
  it did install is not used by these connections. This does turn on rustls's `ring` feature for the
  whole build. An application that also enables `aws-lc-rs` (rustls's default) then has two providers,
  and its own `ClientConfig::builder()` or `ServerConfig::builder()` calls panic unless it first calls
  `CryptoProvider::install_default`.

### OCPP 1.6J security whitepaper

Checked against [the copy in this repository](docs/ocpp/v16/ocpp-1.6-security-whitepaper-edition-2.pdf).
This is not a statement of conformance with any security profile, and nothing was checked against OCPP
2.0.1.

- It puts the Central System's name in the certificate's commonName (A00.FR.510) and advises against a
  subjectAltName. **The `rustls` backend refuses a certificate made that way.** The default backend
  accepts one only on Linux with OpenSSL older than 4.1, and only when the URL gives the server's DNS
  name: OpenSSL 4.1 no longer reads the commonName, and an IP address is matched against the
  subjectAltName only. 1.0 behaved the same way on the same system. Put the name in the subjectAltName.
- It lets a Charge Point support either the two `TLS_ECDHE_ECDSA_WITH_AES_*_GCM` suites or the two
  `TLS_RSA_WITH_AES_*_GCM` suites (A00.FR.318, A00.FR.422). The `rustls` backend offers the ECDHE pair
  and none of the `TLS_RSA` suites.

### Changed

- The demo Docker image is built without a TLS backend (the demo CSMS speaks plain `ws://`) and no
  longer needs the OpenSSL packages.
- OCPP 2.1, which the 1.0.0 notes expected in 1.1, is not in this release.

## [1.0.1] - 2026-12-05

The first release on crates.io. The code is the same as 1.0.0.

### Added

- The four library and simulator crates are published on crates.io as `mobilityhub-ocpp-types`,
  `mobilityhub-ocpp-messages`, `mobilityhub-ocpp-transport` and `mobilityhub-ocpp-cp`. `ocpp-conformance`
  stays unpublished. Code still imports them as `ocpp_types`, `ocpp_messages`, `ocpp_transport` and
  `ocpp_cp`.
- Each published crate carries the MIT `LICENSE` file.
- CI job "Package (crates.io dry run)": `cargo publish --dry-run` of the four crates on every pull request,
  so a change that breaks packaging fails before a release.

### Changed

- The install snippets in the READMEs use crates.io versions (`mobilityhub-ocpp-transport = "1.0"`). A git
  dependency on a tag still works; 1.0.0 exists only as the git tag `v1.0.0`.
- The 2.0.1 simulator's default `SecurityCtrlr.OrganizationName` is `ocpp-rs` (it named another product).
  Test fixtures use `com.example` vendor ids, links point at `mobilityhub-vn/ocpp-rs`, and comments and
  READMEs no longer name projects outside this repository.

## [1.0.0] - 2026-12-05

The first stable release. OCPP 1.6J and OCPP 2.0.1 are both supported. This version is distributed as a
git tag and a GitHub Release; the crates are not published on crates.io yet, but their packages are named
for it, `mobilityhub-ocpp-*` (see [RELEASING.md](RELEASING.md)).

### Added

#### Framing and types (`ocpp-types`)

- Frames go on the wire as OCPP-J arrays: `[2, uniqueId, action, payload]`, `[3, uniqueId, payload]` and
  `[4, uniqueId, errorCode, errorDescription, errorDetails]`, decoded by their MessageTypeId. A CALLERROR
  without its trailing details is read with `{}`; any other shape is refused.
- The OCPP 2.0.1 RPC error codes `RpcFrameworkError` and `MessageTypeNotSupported`, and
  `CallErrorCode::for_version`, which spells a malformed-payload code as the version does
  (`FormationViolation` in 1.6J, `FormatViolation` in 2.0.1).
- `OcppVersion::subprotocol()` and `OcppVersion::from_subprotocol()` map a version to and from its
  WebSocket subprotocol (`ocpp1.6`, `ocpp2.0.1`).
- The OCPP-J envelope: CALL, CALLRESULT and CALLERROR frames, the full set of CALLERROR codes, and the
  `OcppError` type with a default description for every code (#379). Inbound CALLERROR frames are
  decoded by their message-type discriminator (#321), and a CALLERROR with an out-of-spec error code
  still resolves the CALL it answers (#381).
- `Display` for the three frame envelopes (#332); a caller-supplied CALL `unique_id` is used verbatim
  (#288).
- 1.6J enums modelled to the reference, including the `ConfigurationKey` enum with its 54 wire strings
  (#350), the three Measurand values that were missing (#269), and the reconciled `FirmwareStatus` and
  `MessageTrigger` member sets (#376).
- 2.0.1 data types and enums for the whole FINAL schema set, split into enum and datatype modules
  (#126), including the open recommendation vocabularies: `SecurityEventType` (#358), the device-model
  component, controller and variable name catalogs (#359 to #370), and `StatusInfoReasonType` and
  `StandardizedUnitsOfMeasureType` (#372).

#### OCPP 1.6J messages (`ocpp-messages`)

- All 39 1.6J messages as typed requests and responses: the 28 messages of the base specification, with
  Smart Charging, Reservation, Local Authorization List and TriggerMessage (#8), and the 11 messages of
  the security extension (#12). Each is round-tripped in serde and checked against its bundled schema.
- A typed `ConfigurationValidator` for configuration keys and values.

#### OCPP 2.0.1 messages (`ocpp-messages`)

- All 64 2.0.1 CALL messages and their CALLRESULTs (#108 to #255), one module per message (#124), each
  round-tripped in serde and validated against the 2.0.1 FINAL JSON schemas: provisioning, device model
  and monitoring, authorization and local list, transactions and metering, smart charging, reservations,
  display messages, firmware, certificates and ISO 15118, diagnostics and logging, customer information,
  data transfer.

#### Schema validation (`ocpp-messages`)

- `SchemaValidator::v16j()` and `SchemaValidator::v201()`, backed by the official JSON schemas bundled in
  the crate (78 schema files for 1.6J, 128 for 2.0.1; the 2.0.1 set is draft-06, 1.6J draft-04) (#15, #33).
- Schema violations map to the CALLERROR code the reference uses, by the violated keyword (#38), and the
  CALLERROR details carry the triggering message context (#313).

#### Dispatcher and routing (`ocpp-messages`)

- The version-generic `ActionDispatcher` with `on` and `after` handlers, a per-route validation opt-out
  (#282), handlers that receive the CALL's `unique_id` (#317), `after` hooks that receive the handler's
  response (#388, #393), and a distinction between `NotImplemented` and `NotSupported` for unrouted
  actions, with the negotiated version in the cause (#276, #405). Outgoing CALLRESULTs are validated
  before they leave the dispatcher (#335). 2.0.1 CALLs route through the same dispatcher (#259).
- Handlers that know which station is calling: `ActionDispatcher::on_with_context` and
  `after_with_context` receive a `CallContext` (unique id, charge point id, connection id, OCPP version)
  beside the request; `dispatch_with_context` supplies it. `SchemaValidator::for_version` and
  `SchemaValidator::ocpp_version` name a validator's version.

#### Transport server and client (`ocpp-transport`)

- `OcppServer`: a real WebSocket server with one task per charge point (#19), OCPP-J subprotocol
  negotiation for `ocpp1.6` and `ocpp2.0.1` (#338), and handshake checks that reject an empty or
  whitespace-only charge-point id (#309, #330).
- `OcppServer::call` and typed helpers for CSMS-initiated commands: remote start and stop (#49), `Reset`
  (#53), `GetConfiguration` and `ChangeConfiguration` (#58), `ClearCache` (#60), `TriggerMessage` (#61),
  `GetDiagnostics` (#69), `UpdateFirmware` (#70), `ReserveNow` and `CancelReservation` (#71), charging
  profiles and composite schedules. The call path validates the outbound CALL and the inbound CALLRESULT
  when a validator is attached (#384).
- `WebSocketClient` and the pending-call map that correlates a CALL with its response; a timed-out call
  removes its own pending entry (#10, #323). The server tears down a session without evicting a newer
  session of the same charge point (#50).
- One listener for 1.6J and 2.0.1 stations: `central_system_service_dual` and `VersionRouter` answer each
  station with the handlers and schemas of the version it negotiated. `OcppServer::with_validator` keeps
  one validator per version, and `call()` validates a command with the addressed station's.
- `MessageHandler::handle_message_from` with a `MessageContext` (connection id, charge point id,
  subprotocol, version): the server passes it for every inbound CALL. The default forwards to
  `handle_message`.
- A malformed inbound CALL that still carries a message id is answered with a CALLERROR,
  `RpcFrameworkError` or `MessageTypeNotSupported` on 2.0.1 and `FormationViolation` or `GenericError` on
  1.6J, by the server and the client alike. A malformed CALLRESULT or CALLERROR is not answered; a
  malformed CALLRESULT fails the call waiting for it at once with `ProtocolViolation` instead of at its
  timeout.

#### CSMS builders and events (`ocpp-transport`)

- Batteries-included CSMS builders for 1.6J and 2.0.1: `central_system_dispatcher`,
  `central_system_server`, `central_system_service` (#40, #386, #389) and the `_v201` counterparts (#343).
  They answer `BootNotification`, `Heartbeat` and `StatusNotification` (and `TransactionEvent` for
  2.0.1), attach the schema validators, and leave authorization and transaction policy to you.
- The builders also acknowledge every station-initiated notification and report: on 1.6J `MeterValues`,
  `DiagnosticsStatusNotification`, `FirmwareStatusNotification`, `LogStatusNotification`,
  `SecurityEventNotification` and `SignedFirmwareStatusNotification`; on 2.0.1 `MeterValues`, the
  firmware, log and security notifications, `NotifyEvent`, `NotifyReport`, `NotifyMonitoringReport`,
  `NotifyDisplayMessages`, `NotifyCustomerInformation`, `ReportChargingProfiles`,
  `ReservationStatusUpdate`, `NotifyChargingLimit`, `ClearedChargingLimit` and `NotifyEVChargingSchedule`.
  `DataTransfer` is answered `UnknownVendorId`. `Authorize`, certificate signing and `NotifyEVChargingNeeds`
  stay with the host.
- The `TransportEvent` stream for hosts that embed the CSMS: `Connected` (with the charge point id, the
  negotiated version and the peer address), `Disconnected`, `MessageReceived`; for 1.6J stations
  `StatusNotification` (#47), `TransactionStarted`, `TransactionStopped` (#66), `MeterValues` and
  `BootNotification` (#345); for 2.0.1 stations `BootNotificationV201`, `StatusNotificationV201`,
  `TransactionEventV201` and `MeterValuesV201`, each carrying the whole request. A typed event is sent
  only after the handler accepted the CALL.
- Runnable examples `csms_cdr` (a charge detail record from a start and stop pair, #344) and
  `csms_location` (a location and EVSE inventory from boot and status events, #348); a demo `csms`
  example and a Dockerfile that runs it.

#### Charge Point simulator, OCPP 1.6J (`ocpp-cp`)

- `ChargePoint` with a connector state machine, boot with retry, heartbeat, `StatusNotification` across
  the boot and transaction lifecycle (#28), `Authorize`, `StartTransaction` and `StopTransaction` (#21),
  and periodic `MeterValues` during a transaction (#22).
- An authorization cache with expiry for offline authorization (#23), and the Local Authorization List
  with `GetLocalListVersion`, `SendLocalList`, a capacity limit and consultation during `authorize`
  (#103, #104, #110).
- Default handlers for the commands a CSMS sends: `Reset` (#53), `RemoteStartTransaction` and
  `RemoteStopTransaction` (#55), `TriggerMessage` including on-demand `MeterValues` (#61, #65),
  `UnlockConnector` (#88), reservations with automatic expiry (#71, #85), `SetChargingProfile`,
  `ClearChargingProfile` and `GetCompositeSchedule` with recurring profiles (#94, #95), `DataTransfer`
  routing (#102), `GetDiagnostics` and `UpdateFirmware` with their status notifications (#69, #70).
- Fault injection for failed diagnostics uploads, firmware downloads and installations, and connector
  unlock outcomes (#83).
- The OCPP 1.6J security extension (security whitepaper edition 2), registered for 1.6J stations only.
  `CertificateSigned` validates the chain, installs it as the Charge Point certificate and clears the
  pending `SignCertificate`; a bad chain is `Rejected` and raises `InvalidChargePointCertificate`.
  `InstallCertificate`, `GetInstalledCertificateIds` and `DeleteCertificate` keep a store of Central
  System and Manufacturer roots, honour `CertificateStoreMaxLength` and `AdditionalRootCertificateCheck`,
  and refuse to delete the Charge Point certificate or the last Central System root on a `wss://` link.
- `ExtendedTriggerMessage` with all seven triggers (`BootNotification`, `LogStatusNotification`,
  `FirmwareStatusNotification`, `Heartbeat`, `MeterValues`, `SignChargePointCertificate`,
  `StatusNotification`); an unknown connector is `Rejected`. The triggered message is sent by the command
  consumer, so the handler never waits for the CSMS.
- `GetLog` answers `Accepted`, `AcceptedCanceled` or `Rejected` with a file name and then streams
  `LogStatusNotification` (`Uploading`, `Uploaded`, or `UploadFailure` under `log_upload_should_fail`) with
  the request's `requestId`. `SignedUpdateFirmware` answers `Accepted`, `AcceptedCanceled`, `Rejected`,
  `InvalidCertificate` or `RevokedCertificate`, then streams `SignedFirmwareStatusNotification` from
  `DownloadScheduled` and `Downloading` to `Installed` (or `DownloadFailed`, `InvalidSignature`,
  `InstallationFailed`), honouring `retrieveDateTime` and `installDateTime`, followed by the
  `FirmwareUpdated` security event.
- `ChargePoint::sign_certificate()`, `security_event_notification(event_type, tech_info)`,
  `send_log_status_notification(status, request_id)` and
  `send_signed_firmware_status_notification(status, request_id)`, each returning
  `OcppError::NotSupported` on a 2.0.1 station. `security_log()` returns a rolling log of the security
  events, `revoke_firmware_signing_certificate(pem)` feeds the firmware certificate revocation list, and
  `installed_root_certificates(use)` and `charge_point_certificate()` read the certificate store.
- The read-only configuration keys `CertificateStoreMaxLength`, `CertificateSignedMaxChainSize` and
  `AdditionalRootCertificateCheck`.

#### Charge Point simulator, OCPP 2.0.1 (`ocpp-cp`)

The simulator speaks 2.0.1 when configured with `ChargePointConfig::for_version(OcppVersion::V201)`
(#419, #422).

- **Provisioning:** version-aware subprotocol offer and 2.0.1 `BootNotification`; `Reset` including a
  scheduled reset once the station is idle (#427, #432, #437); `ChangeAvailability` (#435, #441);
  `TriggerMessage` for status, firmware, log, publish-firmware and certificate-signing messages (#434,
  #438, #586 to #588, #594); `SetNetworkProfile` (#531); `GetBaseReport` and `GetReport` answered through
  `NotifyReport`, paged across `tbc` pages (#462, #487, #575).
- **Device model and monitoring:** `GetVariables` and `SetVariables` (#459, #460); variable monitors
  with `SetVariableMonitoring`, `ClearVariableMonitoring`, `SetMonitoringLevel`, `SetMonitoringBase`,
  `GetMonitoringReport` (#498, #499, #503, #504, #495); `NotifyEvent` when a monitor trips, including on
  a threshold-crossing `SetVariables` write, gated by the active monitoring level (#570, #576, #600).
- **Authorization and local list:** `SendLocalList`, `GetLocalListVersion` (#488), `ClearCache` (#492).
  `ChargePoint::authorize(id_tag)` works on a 2.0.1 station: it sends the 2.0.1 `Authorize` (the tag as an
  `ISO14443` `idToken`), keeps the local list, cache and offline precedence, refreshes the authorization
  cache, and answers in the 1.6J `IdTagInfo` shape: `Accepted`, `Blocked`, `Expired`, `Invalid` and
  `ConcurrentTx` carry over, and `NoCredit`, `NotAllowedTypeEVSE`, `NotAtThisLocation`, `NotAtThisTime`
  and `Unknown` become `Invalid`. New `ChargePoint::authorize_v201(id_token)` returns the full 2.0.1
  answer for a token of any kind (and is `NotSupported` on 1.6J). The `charge_point` example authorizes on
  both versions.
- **Transactions, `TxStartPoint` and `TxStopPoint`:** `TransactionEvent` for the whole lifecycle (#424,
  #425), `RequestStartTransaction` and `RequestStopTransaction` with `remoteStartId`, `groupIdToken` and
  an installed TxProfile (#443, #444, #451, #453, #456), `GetTransactionStatus` (#506), `CostUpdated`
  (#510), `UnlockConnector` with an authorized-versus-stoppable policy (#447, #448, #454), charging-state
  changes and cable-plug events (#580, #581).
  - `TxStartPoint` `EVConnected`: plugging the cable opens the transaction, and authorization folds onto
    it (#582, #595, #596, #598).
  - `TxStartPoint` `PowerPathClosed`: `ChargePoint::power_path_closed(evse_id)` opens or advances the
    transaction (#599, from PR #602).
  - `TxStartPoint` `EnergyTransfer`: new `ChargePoint::energy_transfer_started(evse_id)` (#603).
  - `TxStopPoint`: new `ChargePointConfig::tx_stop_points`. The default is empty, which keeps the
    long-standing behavior that a transaction ends only through an explicit `stop_transaction`. The
    `EVConnected` stop point acts on the new `ChargePoint::unplug_cable(evse_id)` hook and ends the
    transaction with stopped reason `EVDisconnected` and trigger reason `EVDeparted`; the `Authorized`
    stop point acts on `ChargePoint::deauthorize(id_tag)` and ends it with `DeAuthorized` and
    `Deauthorized`. As OCPP 2.0.1 Part 2 requires, the transaction ends as soon as any configured stop
    condition stops holding (#605).
  - `TxStopPoint` `EnergyTransfer` and `PowerPathClosed`: the power path is closed in the charging states
    `Charging` and `SuspendedEV`, and energy flows only in `Charging`. Under `EnergyTransfer` the
    transaction ends when the state leaves `Charging`; under `PowerPathClosed` when the power path opens
    (the state goes to `EVConnected` or `SuspendedEVSE`). It ends with one `TransactionEvent(Ended)` with
    trigger reason `ChargingStateChanged` and stopped reason `StoppedByEV` when the new state is
    `SuspendedEV`, `Local` otherwise, through the same claimed `stop_transaction` path and with the
    connector's latest energy reading. Without the stop point the same hooks are one `Updated`. New hooks
    `ChargePoint::energy_transfer_stopped(evse_id, suspended_by_ev)` (`Charging` to `SuspendedEV` or
    `SuspendedEVSE`) and `ChargePoint::power_path_opened(evse_id)` (to `EVConnected`); the stop points
    also act on `transition_charging_state` and `plug_in_cable`.
  - `TxStartPoint` and `TxStopPoint` `ParkingBayOccupancy`: new `ChargePoint::ev_detected(evse_id)` opens
    the transaction under the start point (`Started`, trigger reason `EVDetected`, charging state `Idle`,
    not authorized, and a later `start_transaction` folds onto it); new `ChargePoint::ev_departed(evse_id)`
    ends it under the stop point (`EVDeparted`, `EVDisconnected`).
  - `TxStartPoint` and `TxStopPoint` `DataSigned` cannot be modelled and are refused:
    `ChargePoint::new` returns a configuration error for a `tx_start_points` or `tx_stop_points` list that
    names it, and `SetVariables` answers `Rejected` for it.
  - The device model has `TxCtrlr.TxStartPoint` and `TxCtrlr.TxStopPoint` (`MemberList`, read-write,
    reported with the supported members as `valuesList`). `tx_start_points` and `tx_stop_points` seed them
    and the station acts on their live value: `GetVariables` reads the current lists, `SetVariables`
    changes what the simulator acts on (`Rejected` for an unknown member or `DataSigned`), and
    `GetBaseReport` and `GetReport` include them. New `ChargePoint::tx_start_points()` and
    `ChargePoint::tx_stop_points()` read the sets in force.
- **Smart charging:** `SetChargingProfile`, `ClearChargingProfile`, `GetChargingProfiles`,
  `GetCompositeSchedule` (#472, #477, #479, #480); the installed TxProfile is enforced on periodic
  metering with composite-schedule resolution, `minChargingRate` and phase conversion (#463, #466, #468,
  #473); `TxDefaultProfile` and the station-wide ceiling purposes (#512, #515, #549, #554, #565);
  `NotifyChargingLimit` and `ClearedChargingLimit` (#566); `NotifyEVChargingNeeds` and
  `NotifyEVChargingSchedule`, chained into an ISO 15118 smart-charging negotiation (#568, #578).
- **Reservations:** `ReserveNow`, `CancelReservation`, and `ReservationStatusUpdate` on expiry (#483,
  #484, #548).
- **Display messages:** `SetDisplayMessage`, `GetDisplayMessages`, `ClearDisplayMessage` (#507, #513,
  #514).
- **Firmware:** `UpdateFirmware` with its `FirmwareStatusNotification` stream, `PublishFirmware` with its
  progress stream, and `UnpublishFirmware` (#533, #535, #539, #543, #544).
- **Certificates and ISO 15118:** `InstallCertificate`, `GetInstalledCertificateIds`,
  `DeleteCertificate`, `CertificateSigned` correlated to a pending `SignCertificate` request,
  `SignCertificate`, `GetCertificateStatus`, `Get15118EVCertificate` and `SecurityEventNotification`
  (#520, #523, #524, #525, #552, #555, #557, #560, #563).
- **Diagnostics and logs:** `GetLog` with its `LogStatusNotification` stream (#527, #529).
- **Customer information:** `CustomerInformation` with `NotifyCustomerInformation` (#536, #541).
- **Data transfer:** `DataTransfer` in both directions (#478, #572).

#### Conformance suite (`ocpp-conformance`)

- A test suite ported from the mobilityhouse/ocpp reference tests: frame pack and unpack with
  property-based fuzzing (#408, #412, #414), CALLERROR codes and descriptions (#267), enum wire strings
  for 1.6J and 2.0.1 (#265, #271, #274), the 2.0.1 data types (#273 to #287), schema validation for both
  versions (#270, #294), field wire spellings (#315), routing (#272, #395, #396, #416), validator lookup
  (#413), the connect path and connection lifecycle (#327, #329), and `call()` error and timeout
  semantics (#320).
- End-to-end tests between a real `OcppServer` and a real `ChargePoint`: a full 1.6J session (#29), the
  remote commands, reservations, smart charging, local list, firmware, diagnostics and `TriggerMessage`
  suites, a wire-level CALLERROR test over a real socket (#401), and the 2.0.1 boot handshake and routing
  (#422, #403).
- A 2.0.1 session end to end (`v201_cp_session_e2e`): `Authorize`, a local transaction, a
  `RequestStartTransaction` from the CSMS, and a `SetVariables` / `GetVariables` round trip that changes
  what the station does. The 1.6J security extension end to end (`security_extension`).
- `ocpp-transport`'s `dual_version` suite: one listener serving both versions, frames typed by hand as
  another vendor's station sends them (the OCPP-J specification's own example), malformed frames, and
  outbound validation by the station's version.

#### CI and repository

- A CI pipeline of format, clippy with `-D warnings` on a pinned toolchain, tests on stable, beta and
  nightly, coverage, documentation with `--deny warnings`, MSRV, `cargo audit` and the conformance suite
  (#27, #591). The `docs` job is pinned to toolchain 1.99.0 like `lint` (#593).
- A pull request template with a required "Real use case" section (#67).
- Release documents: `README.md`, `CONTRIBUTING.md` with the supported-version matrix (#31),
  `SECURITY.md`, `RELEASING.md`, and a README for each crate.

### Changed

- The workspace version is 1.0.0 and the repository URLs point at `mobilityhub-vn/ocpp-rs`.
- The packages are renamed `mobilityhub-ocpp-types`, `mobilityhub-ocpp-messages`,
  `mobilityhub-ocpp-transport` and `mobilityhub-ocpp-cp`, because `ocpp-types` on crates.io belongs to
  another project. The library names are unchanged (`ocpp_types`, `ocpp_messages`, `ocpp_transport`,
  `ocpp_cp`), so no `use` changes. A git dependency now names the package, as in
  `mobilityhub-ocpp-transport = { git = "https://github.com/mobilityhub-vn/ocpp-rs", tag = "v1.0.0" }`
  (or keeps its old key with `package = "mobilityhub-ocpp-transport"`), and `cargo -p` takes the new
  names. The directories under `crates/` and `ocpp-conformance` keep their names.
- The configuration structs `ChargePointConfig`, `TransportConfig`, `CentralSystemConfig` and
  `CentralSystemConfigV201` are `#[non_exhaustive]`, so later 1.x releases can add settings. Outside their
  crate, build them from `default()` (or `ChargePointConfig::for_version`) and assign the fields you need;
  a struct literal, even with `..Default::default()`, no longer compiles. `ChargePointConfig` has a new
  field, `tx_stop_points`.
- The enums that later protocol work will extend are `#[non_exhaustive]`: `OcppVersion`, `MessageType`,
  `Message`, `RawMessage`, `CallErrorCode`, `OcppError`, `SchemaKeyword`, `TransportEvent`,
  `TransportError`, `ChargePointEvent`, `ChargePointError`, `ErrorSeverity`, `ErrorCategory` and the
  simulator's outcome enums. A `match` on one of them outside its crate needs a wildcard arm. OCPP 2.1 is
  planned for 1.1 and can then arrive without a breaking release.
- `ConnectionInfo`, `MessageContext` and `CallContext` are `#[non_exhaustive]`.
- `central_system_server` and `central_system_server_v201` (and the `_service` builders) accept only
  their own version's subprotocol, so a station of the other version is refused in the handshake instead
  of being misread. Use `central_system_service_dual` to serve both.
- The 1.6J command helpers on `OcppServer` (`reset`, `remote_start_transaction`, ...) answer
  `NotSupported` for a station that negotiated 2.0.1; send it the `ocpp_messages::v201` request with
  `call()`.
- `ActionDispatcher::ocpp_version()` returns `Option<OcppVersion>` and `SchemaValidator::ocpp_version()`
  returns `OcppVersion`, instead of version strings.
- `MessageSerializer` takes an `OcppVersion` instead of a version string, and `SerializationRules` keeps
  only the setting it applies, `max_message_size` (build it with `with_max_message_size`). Its payload
  helpers no longer take a version.
- `ChargePoint::new` refuses a `protocol_version` other than 1.6J and 2.0.1.
- A 2.0.1 station whose CALL fails schema validation or decoding is answered `FormatViolation`, the
  2.0.1 code, instead of the 1.6J `FormationViolation`; by the server, the dual listener and the
  simulator.
- A `DispatchHandler` bound to one version answers a CALL from a station that negotiated the other
  with `NotSupported`, instead of reading it with the wrong version's handlers and schemas. This
  matters for an `OcppServer::new` whose subprotocols were left at the default (both versions).
- Simulator, 2.0.1: the `Updated(Authorized)` event of an authorization folded onto an open
  transaction carries the authorizing `idToken`. An `Ended` for a transaction nobody authorized omits
  `idToken`. `authorize_v201` caches only ISO 14443 tokens, the kind `authorize` presents.
- Simulator: the `DataSigned` start and stop points are refused only for a 2.0.1 station; a 1.6J
  station ignores the point lists.
- `ChargePointConfig::tx_start_points` and `tx_stop_points` are the sets the station starts with: they seed
  the device-model variables `TxCtrlr.TxStartPoint` and `TxCtrlr.TxStopPoint`, and the station acts on the
  live value, which a CSMS can change.
- `ChargePoint::new` returns a configuration error for a `tx_start_points` or `tx_stop_points` list that
  names `DataSigned`.
- `ChargingStateChangeOutcome` has a new variant, `Ended { transaction_id }`: a state change that stopped
  an `EnergyTransfer` or `PowerPathClosed` stop point ended the transaction. A `match` on the outcome that
  has no wildcard arm must handle it.
- `TransportConfig::enable_compression` is kept but has no effect: permessage-deflate is not negotiated.
  `TransportConfig::message_buffer_size` is kept but documented as reserved: nothing reads it in 1.0, and
  the internal queues are unbounded `mpsc` channels.
- Every crate has `readme = "README.md"` and inherits `publish = false` from the workspace.
- `ocpp_transport::OcppServer` is re-exported at the crate root (it was reachable only as
  `ocpp_transport::server::OcppServer`).
- The reserved fields are documented as such: `ChargePointConfig::{auto_reconnect,
  connection_retry_interval, max_connection_retries}` (not read in 1.0).
  `TransportEvent::Connected::remote_addr` is the peer's IP address and port on the server side and the
  URL on the client side.
- The `Dockerfile` builds and runs the demo CSMS example instead of the conformance crate.
- Documentation of the 2.0.1 `TriggerMessage` behavior now matches the emit wiring (#590, from PR #604).
- Documentation of `SetMonitoringBase`: the selected base is stored but inert for a station that models
  only CSMS-installed monitors, and `HardWiredOnly` is answered `NotSupported` (#601).
- Documentation of the JSON float limit (#411): `serde_json` may change a long-mantissa `f64` by one unit
  in the last place across a decode and re-encode; integers and short decimals round-trip exactly; 1.6J
  meter values are strings on the wire and unaffected; 2.0.1 `sampledValue.value` is a JSON number.
  `arbitrary_precision` is deliberately not enabled.

### Removed

- Scaffolding that described things that were never built: `docker-compose.yml` (Postgres, Redis, an HTTP
  API and metrics), `config/default.toml`, `scripts/db/init.sql`, and
  `docs/interactive-connector-actions.md` (it documented an `ocpp-cli` binary removed in #6).
- `ocpp_messages::MessageRouter` and the `ocpp_messages::MessageHandler` trait. The router was a stub
  whose `route` always returned `NotSupported`; use `ActionDispatcher`, which does the routing.
- The stale `cargo audit` ignore list in `.cargo/audit.toml`: every advisory on it was for a crate no
  longer in the dependency tree.
- All Cargo features. None of them gated any code: `ocpp16j`, `ocpp201` and `all-versions` on
  `ocpp-types` and `ocpp-messages`, and `client`, `server`, `tls` and `compression` on `ocpp-transport`.
  1.0 has no Cargo features; remove them from any `features = [...]` list or `default-features = false`
  that names them. Both OCPP versions, the client and the server are always compiled.
- Placeholders that were never wired to anything: `TransportEvent::MessageSent` and
  `TransportEvent::Error` (never emitted), the `OcppClient` stub, `MessageEnvelope`, `TransportStats` and
  the `utils` module of `ocpp-transport`, `BatchSerializer` (OCPP has no batches), and
  `OcppError::Database` and `OcppError::RateLimitExceeded` (never raised).
- The `Transport` trait: its `state()` always answered `Connected`. `WebSocketClient` keeps
  `send_message`, `close` and `connection_id` as its own methods; `state_async()` reports the real state.

### Fixed

Notable fixes made on the way to 1.0.0:

- Simulator, 2.0.1: authorizing a vehicle detected in the bay but not yet plugged in moved the
  transaction to `Charging` and energised the connector; the plug-in then read as the power path
  opening and ended the transaction under a `PowerPathClosed` stop point. The authorization now keeps
  the transaction `Idle`, and the plug-in reports `EVConnected` and starts charging. A state change that
  waited while another ended the transaction no longer reports an `Updated` after the `Ended`.
- Simulator, 1.6J: a `SignedUpdateFirmware` could cancel a rollout that had begun installing between
  the decision and the start of the new rollout; the check is now made under one lock.
- **Wire format.** Frames were serialized as JSON objects (`{"0":"CALL","1":"<id>",...}`), not the
  OCPP-J arrays every other implementation sends, so the server and the simulator only understood each
  other: a real charge point's frames were dropped as malformed, and a real CSMS could not read the
  simulator. Frames are now OCPP-J arrays in both directions.
- The 1.6J security extension types now match the whitepaper schemas:
  `GetInstalledCertificateIdsResponse` uses the 1.6J key `certificateHashData` (it had the 2.0.1
  `certificateHashDataChain`), `requestId` is optional on `LogStatusNotification` and
  `SignedFirmwareStatusNotification`, and `FirmwareType.signature` is required.
- Schema validation accepts one-decimal charging limits under `multipleOf: 0.1` (#18).
- A reconnecting charge point is no longer evicted by the teardown of its previous session (#50).
- The two spec-defined CALLERROR codes the enum was missing now parse (#261).
- `SetChargingProfile` with purpose `TxProfile` is refused when no transaction is active on the connector
  (#123).
- A pending CSMS-initiated CALL is resolved at once by an inbound CALLERROR that carries an out-of-spec
  error code, instead of waiting for the timeout (#381).
- The `GetLog` response status is typed `LogStatus` (#307).
- Whitespace-only charge-point ids are rejected in the live handshake, not only in the pure parser (#330).
- Clippy 1.99.0 no longer fails the lint job on code generated by `#[async_trait]` (#591).
- `OcppServer::cleanup_idle_connections` closed healthy stations: nothing refreshed a connection's
  `last_activity`, and `ConnectionInfo::is_idle` compared whole seconds. Every inbound frame now counts
  as activity, the comparison is exact, and an evicted session is actually closed at once, even with a
  CSMS call in flight: its socket closes, its pending calls fail, and it emits exactly one `Disconnected`
  with reason `"Idle timeout"`, however often the cleanup runs. Before, it was only dropped from the
  connection table.
- Charge point simulator: two stop paths racing on one transaction (a driver stop, a TxStopPoint,
  `UnlockConnector`, `Reset`) could both close it, sending `Finishing`/`Available` twice. A stop now
  claims the transaction first; the second gets `NotFound`. A 2.0.1 `TransactionEvent(Ended)` that
  fails no longer drops the session: the transaction stays open and a retried stop sends the same
  `Ended`, with the same `seqNo`.
- `ocpp_messages::serialization::format::validate_json_structure` read the MessageTypeId through a cast
  to `u8`, so `[258, ...]` passed as a CALL. It now compares the whole integer. The decoder the server and
  client use was not affected.

### Security

- Dependencies updated in `Cargo.lock` for the RustSec advisories open on 2026-12-05, all within MSRV
  1.88: `h2` 0.4.21 (RUSTSEC-2026-0258, unbounded empty DATA frames), `url` 2.5.9 (RUSTSEC-2026-0592,
  stack overflow in `Url::origin()`), `tokio` 1.54.1 (RUSTSEC-2026-0386, `AsyncFd` I/O safety) and
  `anyhow` 1.0.105 (RUSTSEC-2026-0190, `downcast_mut` unsoundness) and `rustix` 1.1.6 (RUSTSEC-2026-0486,
  xattr functions). The yanked `pin-project-lite` 0.2.17 is replaced by 0.2.19. None of them was reachable
  through ocpp-rs: the server speaks HTTP/1.1 only, so `h2` never serves a peer, and neither ocpp-rs nor
  its WebSocket, TLS and schema crates call `Url::origin()`, `AsyncFd`, `downcast_mut` or the xattr
  functions.
- The demo Docker image runs `apt-get upgrade` in its runtime stage, which takes the Debian fixes for the
  HIGH CVEs found in `debian:bookworm-slim` (CVE-2025-6020 in PAM, CVE-2026-85091 in zlib,
  CVE-2026-124851 in zstd).
- CI's Security Audit job runs `cargo audit --deny unsound --deny yanked` on the committed `Cargo.lock`.
  It used `rustsec/audit-check`, which regenerated the lock file first and so audited the newest
  compatible versions, not the locked ones: it stayed green while the lock held the advisories above.

### Known limitations

The full list, with reasons, is in the [README](README.md#known-limitations). In short:

- The server has no TLS termination and no HTTP Basic Auth; use a reverse proxy for OCPP security
  profiles 1 to 3.
- No persistence, metrics endpoint or HTTP API; the host consumes `TransportEvent`s. The server has no
  rate limiting or graceful drain, and the simulator does not reconnect on its own.
- 2.0.1 `TxStartPoint` and `TxStopPoint` `DataSigned` cannot be modelled and are refused. Every other
  start and stop point is acted on, driven by the events the application injects; the simulator has no EV,
  contactor or parking sensor of its own.
- The simulator maps `evseId` to `connectorId` one to one with one connector per EVSE.
- The simulator's 1.6J security extension has no PKI: certificates are judged by PEM armor and size, and
  firmware signatures are not verified.
- OCPP 2.0, OCPP 2.1 and SOAP are not supported. OCPP 2.1 is planned for 1.1.
- Timestamps in the public API are `chrono::DateTime<Utc>`, and RustSec lists `chrono` as unmaintained
  (RUSTSEC-2026-0543, an informational advisory with no known vulnerability). Replacing it changes the
  public types, so it waits for a major version.

### Notes for downstream copies

A downstream project vendors `ocpp-types` and parts of `ocpp-messages` with a sync script. The files it
copies are `crates/ocpp-types/src/{lib,common,error,message,v16j}.rs`
and `crates/ocpp-messages/src/{v16j,validation}.rs`; the package rename to `mobilityhub-ocpp-*` moves none
of them. Changes in those files that a copy will see when it
syncs to 1.0.0, from the history of those paths:

- 1.6J types and messages: the `GetLog` response status type changed to `LogStatus` (#307); the
  `ConfigurationKey` enum was added (#350); three Measurand values were added (#269); the `FirmwareStatus`
  and `MessageTrigger` members were reconciled (#376).
- Envelope and errors: the two missing CALLERROR codes (#261), decoding by message-type discriminator
  (#321), default descriptions for error codes (#379), `Display` for the frame envelopes (#332),
  caller-supplied CALL `unique_id` (#288).
- `ocpp-types/src/lib.rs` now declares `pub mod v201;`, which the sync script strips.
- In this release: `Message` and the three frame structs serialize as OCPP-J arrays (the copy decodes the
  wire through `RawMessage`, which was already the array form, so it is unaffected); two CALLERROR codes
  added (`RpcFrameworkError`, `MessageTypeNotSupported`); `OcppVersion::subprotocol` and
  `from_subprotocol` added; `OcppError::Database` and `RateLimitExceeded` removed; `#[non_exhaustive]` on
  `OcppVersion`, `MessageType`, `Message`, `RawMessage`, `CallErrorCode`, `OcppError` and
  `SchemaKeyword`; in `v16j.rs`, `GetInstalledCertificateIdsResponse::certificate_hash_data` (was
  `certificate_hash_data_chain`), `Option<i32>` request ids on the two status notifications and a required
  `FirmwareType::signature`. None of these names is used in that copy outside the copied files.

To list every commit that touched the copied paths since the last sync, run
`git log --oneline <last-synced-commit>..v1.0.0 -- crates/ocpp-types/src crates/ocpp-messages/src/v16j.rs crates/ocpp-messages/src/validation.rs`.

[Unreleased]: https://github.com/mobilityhub-vn/ocpp-rs/compare/v1.1.0...HEAD
[1.1.0]: https://github.com/mobilityhub-vn/ocpp-rs/releases/tag/v1.1.0
[1.0.1]: https://github.com/mobilityhub-vn/ocpp-rs/releases/tag/v1.0.1
[1.0.0]: https://github.com/mobilityhub-vn/ocpp-rs/releases/tag/v1.0.0
