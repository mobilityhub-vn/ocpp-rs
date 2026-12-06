# ocpp-cp

A Charge Point simulator for [ocpp-rs](../../README.md), speaking OCPP 1.6J or OCPP 2.0.1. Use it to test a
CSMS in development and CI. It is not meant to run on real charging hardware.

## What is in it

- **`ChargePoint`**: `new(config)`, `start()` (initialize connectors, connect, boot), `connect()`, `disconnect()`,
  `stop()`, `is_connected()`, `registration_status()`. `on(handler)` and `after(hook)` replace or extend the
  default handlers. `call(request)` sends a typed CALL to the CSMS. `take_event_receiver()` gives a stream of
  `ChargePointEvent`s.
- **`ChargePointConfig`**: identity (`charge_point_id`, `central_system_url`, `vendor_info`),
  `connector_count`, intervals, `validate_payloads` (default on), fault injection for diagnostics, log,
  firmware and unlock outcomes, `tx_start_points` and `tx_stop_points` (2.0.1; they seed the device-model
  variables `TxCtrlr.TxStartPoint` and `TxCtrlr.TxStopPoint`, and `new` refuses a list that names
  `DataSigned`). `for_version(OcppVersion::V201)` gives a default config that offers the `ocpp2.0.1`
  subprotocol. The simulator connects to
  `<central_system_url>/ocpp/<charge_point_id>`.
- **Driving a session**: `authorize(id_tag)`, `start_transaction(connector, id_tag, meter_start)`,
  `stop_transaction(transaction_id, meter_stop, reason)`, `plug_in` / `plug_out`, `set_fault` / `clear_fault`.
  On a 2.0.1 station `authorize` sends the 2.0.1 `Authorize` (the tag as an `ISO14443` `idToken`) and answers
  in the 1.6J `IdTagInfo` shape (`NoCredit`, `NotAllowedTypeEVSE`, `NotAtThisLocation`, `NotAtThisTime` and
  `Unknown` become `Invalid`); `authorize_v201(id_token)` returns the full 2.0.1 answer. The transaction
  calls send `TransactionEvent` messages.
- **2.0.1 hooks**: `plug_in_cable(evse_id)`, `power_path_closed(evse_id)`, `energy_transfer_started(evse_id)`,
  `ev_detected(evse_id)`, `unplug_cable(evse_id)`, `ev_departed(evse_id)`, `energy_transfer_stopped(evse_id,
  suspended_by_ev)`, `power_path_opened(evse_id)`, `transition_charging_state(evse_id, state)` and
  `deauthorize(id_tag)` model the physical and authorization events that start and stop a transaction
  under the configured `TxStartPoint` and `TxStopPoint`. The hooks that move the charging state return a
  `ChargingStateChangeOutcome` (`Emitted`, `Redundant`, `NoTransaction`, `Opened` or `Ended`); the hooks that
  only end a transaction return a `TxStopPointOutcome`. `tx_start_points()` and `tx_stop_points()` read the
  sets in force. Further `request_*` methods originate CP-initiated messages (certificates, charging needs,
  security events, `DataTransfer`).
- **Start and stop points**: every `TxStartStopPointEnumType` member but `DataSigned` is acted on.
  `Authorized`, `EVConnected`, `PowerPathClosed`, `EnergyTransfer` and `ParkingBayOccupancy` open a
  transaction; `Authorized`, `EVConnected`, `ParkingBayOccupancy`, `EnergyTransfer` and `PowerPathClosed`
  end one. The power path is closed in the charging states `Charging` and `SuspendedEV`, and energy flows
  only in `Charging`; an `EnergyTransfer` stop point ends the transaction when the state leaves `Charging`,
  a `PowerPathClosed` one when the power path opens (`EVConnected` or `SuspendedEVSE`), with
  `triggerReason = ChargingStateChanged` and `stoppedReason` `StoppedByEV` for a move to `SuspendedEV` and
  `Local` otherwise. The sets live in the device model as `TxCtrlr.TxStartPoint` and `TxCtrlr.TxStopPoint`
  (`MemberList`, read-write): a CSMS reads and changes them with `GetVariables` and `SetVariables`
  (`DataSigned` and unknown members are `Rejected`), and they appear in `GetBaseReport` and `GetReport`.
- **Handled CSMS commands**: for 1.6J the core, reservation, smart charging, local list, firmware,
  diagnostics and trigger commands, and the security extension (see below); for 2.0.1 the handlers listed in
  the [CHANGELOG](../../CHANGELOG.md).
- **1.6J security extension** (security whitepaper edition 2), on a 1.6J station only:
  `CertificateSigned`, `InstallCertificate`, `GetInstalledCertificateIds`, `DeleteCertificate`,
  `ExtendedTriggerMessage`, `GetLog` and `SignedUpdateFirmware` have real behaviour and the spec status
  values. `GetLog` and `SignedUpdateFirmware` answer first and then stream `LogStatusNotification` and
  `SignedFirmwareStatusNotification`, each carrying the `requestId`, from the command consumer task (a handler
  never waits for the CSMS). To originate messages: `sign_certificate()`,
  `security_event_notification(event_type, tech_info)`, `send_log_status_notification(status, request_id)` and
  `send_signed_firmware_status_notification(status, request_id)`; each returns `OcppError::NotSupported` on a
  2.0.1 station. `security_log()` is the rolling log of security events. There is no PKI: certificates are
  judged on their PEM form and hashes are placeholders, as on the 2.0.1 side.
- **Modules**: `auth_cache`, `local_list`, `charging_profiles`, `composite`, `connector`, `state_machine`,
  and `v201_*` stores for the device model, certificates, display messages, firmware and so on.

## Use

```toml
mobilityhub-ocpp-cp = "1.1"
```

`wss://` uses `native-tls` by default. For rustls: `default-features = false, features = ["rustls"]`
([the backends](../ocpp-transport/README.md#tls-backend)).

```rust,ignore
use ocpp_cp::{ChargePoint, ChargePointConfig};
use ocpp_types::{common::Reason, ConnectorId};

// OCPP 1.6J; use ChargePointConfig::for_version(OcppVersion::V201) for 2.0.1.
// The config is #[non_exhaustive]: start from a default and set fields.
let mut config = ChargePointConfig::default();
config.charge_point_id = "CP001".to_string();
config.central_system_url = "ws://127.0.0.1:9000".to_string();
let cp = ChargePoint::new(config)?;
cp.connect().await?; // opens the WebSocket and runs BootNotification

let connector = ConnectorId::new(1)?;
cp.authorize("TAG_001").await?;
let tx = cp.start_transaction(connector, "TAG_001", 0).await?;
cp.stop_transaction(tx, 1_000, Reason::Local).await?;
cp.disconnect().await?;
```

Example: `cargo run -p mobilityhub-ocpp-cp --example charge_point -- --url ws://127.0.0.1:9000 --id CP001 --version 1.6`
(or `--version 2.0.1`) against the demo CSMS.

## Limits

- One connector per EVSE: `evseId` equals `connectorId`.
- No automatic reconnect: `auto_reconnect`, `connection_retry_interval` and `max_connection_retries` exist in
  the config but are not read in 1.0. Call `connect()` again.
- `DataSigned` cannot be modelled (the simulator has no signed meter value): `ChargePoint::new` refuses a
  `tx_start_points` or `tx_stop_points` list that names it, and `SetVariables` answers `Rejected`.
- The `EnergyTransfer` and `PowerPathClosed` stop points end a transaction on the change of charging state
  that the driver injects (`energy_transfer_stopped`, `power_path_opened`, `transition_charging_state`,
  `plug_in_cable`); the simulator has no EV or contactor of its own that changes state. The periodic
  `Updated` sample still reports `chargingState = Charging` whatever the injected state.
- `SetMonitoringBase` is stored but changes nothing; `HardWiredOnly` is answered `NotSupported`.
- The 1.6J security extension has no PKI and no secure channel: no X.509 chain, firmware signature or
  validity period is verified, security profiles 1 to 3 are not implemented on the WebSocket, and
  `InstallRebooting` is never produced. Security events are not queued while the link is down.

Back to the [ocpp-rs README](../../README.md). MIT licensed.
