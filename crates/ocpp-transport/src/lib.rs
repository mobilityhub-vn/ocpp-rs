//! # OCPP Transport
//!
//! This crate provides the transport layer implementation for OCPP protocol over WebSocket.
//! It handles WebSocket connections, message framing, and connection management for both
//! client (Charge Point) and server (Central System) sides.

pub mod central_system;
pub mod central_system_v201;
pub mod client;
pub mod dispatch_handler;
pub mod error;
pub mod pending;
pub mod server;
pub mod websocket;

pub use central_system::{
    central_system_dispatcher, central_system_dispatcher_with, central_system_server,
    central_system_server_v201, central_system_service, central_system_service_dual,
    register_default_handlers, CentralSystemConfig,
};
pub use central_system_v201::{
    central_system_dispatcher_v201, central_system_dispatcher_v201_with,
    central_system_handler_v201, central_system_handler_v201_with, central_system_service_v201,
    register_default_handlers_v201, CentralSystemConfigV201,
};
pub use client::WebSocketClient;
pub use dispatch_handler::{DispatchHandler, VersionRouter};
pub use error::*;
pub use pending::{PendingCallMap, PendingGuard};
pub use server::OcppServer;

use chrono::{DateTime, Utc};
use ocpp_messages::Message;
use ocpp_types::common::{MeterValue, Reason};
use ocpp_types::v16j::ChargePointStatus;
use ocpp_types::{OcppResult, OcppVersion};
use std::time::Duration;
use uuid::Uuid;

/// Transport configuration
#[derive(Debug, Clone)]
pub struct TransportConfig {
    /// Maximum message size in bytes
    pub max_message_size: usize,
    /// Connection timeout
    pub connection_timeout: Duration,
    /// How long a CSMS-initiated CALL waits for the matching CALLRESULT/CALLERROR
    /// before failing with [`ocpp_types::OcppError::Timeout`]. Mirrors the CP-side
    /// `ChargePointConfig::call_timeout` and the Python reference's 30 s default.
    pub call_timeout: Duration,
    /// Keep-alive interval
    pub keep_alive_interval: Duration,
    /// Reserved: not read in 1.0. Outbound queues are unbounded `mpsc`
    /// channels; the field is kept so a later release can bound them without
    /// breaking struct-literal construction.
    pub message_buffer_size: usize,
    /// Reserved: has no effect in 1.0. WebSocket `permessage-deflate` is not
    /// negotiated by the client or the server.
    pub enable_compression: bool,
    /// OCPP-J WebSocket subprotocol identifiers.
    ///
    /// Dual-purpose by role:
    /// * **Client** ([`WebSocketClient`]) — the set offered to the CSMS in the
    ///   `Sec-WebSocket-Protocol` handshake header.
    /// * **Server** ([`OcppServer`]) — the set the
    ///   CSMS *accepts*; the handshake negotiates the first entry (server
    ///   preference order) that the station also offered and rejects the
    ///   upgrade (HTTP 400) when the intersection is empty.
    ///
    /// The default lists both spec identifiers (`ocpp1.6`, `ocpp2.0.1`) so a
    /// default `OcppServer` accepts either version; a client that speaks only
    /// one version should narrow this to that single identifier.
    pub sub_protocols: Vec<String>,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            max_message_size: 65536, // 64KB
            connection_timeout: Duration::from_secs(30),
            call_timeout: Duration::from_secs(30),
            keep_alive_interval: Duration::from_secs(60),
            message_buffer_size: 1000,
            enable_compression: false,
            // Spec OCPP-J subprotocol identifiers, in server-preference order
            // (1.6 first). `ocpp2.0` is intentionally absent — it is not a
            // valid OCPP-J identifier (2.0.1 negotiates as `ocpp2.0.1`).
            sub_protocols: vec!["ocpp1.6".to_string(), "ocpp2.0.1".to_string()],
        }
    }
}

/// Connection state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    /// Connection is being established
    Connecting,
    /// Connection is established and ready
    Connected,
    /// Connection is being closed
    Closing,
    /// Connection is closed
    Closed,
    /// Connection failed
    Failed,
}

/// Transport event.
///
/// `#[non_exhaustive]`: later 1.x releases may add events (for example for a
/// new OCPP version), so a `match` needs a wildcard arm.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum TransportEvent {
    /// Connection established.
    Connected {
        /// Id of the connection; later events for it carry the same id.
        connection_id: Uuid,
        /// The peer's network address: on the server ([`OcppServer`]) the
        /// station's `ip:port`; on the client ([`WebSocketClient`]) the URL it
        /// connected to.
        remote_addr: String,
        /// On the server, the charge point id from the connect path
        /// `/ocpp/<id>`: the key that maps `connection_id` to a station. `None`
        /// on the client.
        charge_point_id: Option<String>,
        /// The OCPP version negotiated in the WebSocket handshake, when it is
        /// one this library speaks.
        ocpp_version: Option<OcppVersion>,
    },
    /// Connection closed (by either side, or by
    /// [`OcppServer::cleanup_idle_connections`]).
    Disconnected { connection_id: Uuid, reason: String },
    /// Message received
    MessageReceived {
        connection_id: Uuid,
        message: Message,
    },
    /// A connected charge point reported a connector state change via
    /// `StatusNotification`.
    ///
    /// Emitted by the server's per-CP receive loop in addition to (not instead
    /// of) the default empty CALLRESULT, so a CSMS can *react* to connector
    /// transitions instead of dropping them on the floor. Mirrors the Python
    /// reference's `@on('StatusNotification')` central-system handler
    /// ([`examples/v16/central_system.py`](https://github.com/mobilityhouse/ocpp/blob/master/examples/v16/central_system.py)).
    ///
    /// Carries the originating `cp_id` — which lives at the connection layer, not
    /// in the deserialized payload — so subscribers can tell which charge point
    /// reported the change.
    StatusNotification {
        /// Charge-point id (the WebSocket path segment) that reported the change.
        cp_id: String,
        /// Connector the status applies to (`0` = the charge point as a whole).
        connector_id: u32,
        /// The reported connector status.
        status: ChargePointStatus,
    },
    /// A connected charge point started a transaction (`StartTransaction`).
    ///
    /// Emitted by the server's per-CP receive loop *after* the registered
    /// handler accepts the CALL and the CSMS assigns a `transaction_id` — so the
    /// event carries that id, the key a subscriber correlates the later
    /// [`TransactionStopped`](Self::TransactionStopped) against. The id lives in
    /// the *response* (not the request the dispatcher deserializes), so it is
    /// bridged from there. Mirrors the Python reference's `@on('StartTransaction')`
    /// central-system handler
    /// ([`examples/v16/central_system.py`](https://github.com/mobilityhouse/ocpp/blob/master/examples/v16/central_system.py)).
    ///
    /// Like [`StatusNotification`](Self::StatusNotification), it carries the
    /// originating `cp_id` (which lives at the connection layer, not the payload)
    /// so a host embedding the CSMS can attribute the transaction to a charge
    /// point and synthesize Sessions / CDRs from the lifecycle without parsing
    /// raw frames (issue #66).
    TransactionStarted {
        /// Charge-point id (the WebSocket path segment) that started the transaction.
        cp_id: String,
        /// Connector the transaction runs on.
        connector_id: u32,
        /// The id tag (RFID / token) that authorized the transaction.
        id_tag: String,
        /// Meter reading (Wh) at transaction start.
        meter_start: i32,
        /// Charge-point-reported timestamp of the start.
        timestamp: DateTime<Utc>,
        /// CSMS-assigned transaction id (from the `StartTransaction` response),
        /// echoed by the CP in the paired `StopTransaction`.
        transaction_id: i32,
    },
    /// A connected charge point stopped a transaction (`StopTransaction`).
    ///
    /// Emitted after the registered handler accepts the CALL. `transaction_id`
    /// matches the one from the paired
    /// [`TransactionStarted`](Self::TransactionStarted); `meter_stop − meter_start`
    /// over that pair is the energy (Wh) delivered — the basis of a Charge Detail
    /// Record. Mirrors the reference's `@on('StopTransaction')` handler.
    TransactionStopped {
        /// Charge-point id (the WebSocket path segment) that stopped the transaction.
        cp_id: String,
        /// Transaction id being stopped (matches the paired `TransactionStarted`).
        transaction_id: i32,
        /// Meter reading (Wh) at transaction stop.
        meter_stop: i32,
        /// Charge-point-reported timestamp of the stop.
        timestamp: DateTime<Utc>,
        /// Reason the transaction stopped, when the CP supplies one.
        reason: Option<Reason>,
        /// The id tag that stopped the transaction, when the CP supplies one.
        id_tag: Option<String>,
    },
    /// A connected charge point reported periodic metering (`MeterValues`).
    ///
    /// Emitted by the server's per-CP receive loop after the registered handler
    /// accepts the CALL (like [`TransactionStarted`](Self::TransactionStarted),
    /// only on an accepted CALLRESULT — a refused CALL surfaces nothing). Unlike
    /// the transaction bookends, `MeterValues` recurs *during* an active
    /// transaction, so subscribers can build sub-session energy curves and do
    /// interim billing rather than only reconciling start/stop meter readings.
    ///
    /// All fields come from the request; the originating `cp_id` is bridged from
    /// the connection layer. `transaction_id` is optional in 1.6J `MeterValues`
    /// (a CP may report connector metering outside a transaction), so it is
    /// threaded through only when the CP supplies it. Mirrors the reference's
    /// `@on('MeterValues')` central-system handler
    /// ([`examples/v16/central_system.py`](https://github.com/mobilityhouse/ocpp/blob/master/examples/v16/central_system.py)).
    MeterValues {
        /// Charge-point id (the WebSocket path segment) that reported the values.
        cp_id: String,
        /// Connector the readings apply to (`0` = the charge point as a whole).
        connector_id: u32,
        /// Transaction the readings belong to, when reported during one.
        transaction_id: Option<i32>,
        /// The reported meter values (each a timestamp + sampled values). Carried
        /// as the full list `MeterValues` sends, not flattened, so a subscriber
        /// sees every sample in one event.
        meter_values: Vec<MeterValue>,
    },
    /// A connected charge point announced itself on connect (`BootNotification`).
    ///
    /// Emitted by the server's per-CP receive loop after the registered handler
    /// accepts the CALL (only on an accepted CALLRESULT). Carries the CP's
    /// self-reported identity so a host embedding the CSMS can synthesize
    /// Location / EVSE inventory (e.g. derive OCPI Locations) without parsing raw
    /// frames (issue #66). The originating `cp_id` is bridged from the connection
    /// layer; the vendor/model/serial/firmware fields come from the request.
    /// Mirrors the reference's `@on('BootNotification')` central-system handler
    /// ([`examples/v16/central_system.py`](https://github.com/mobilityhouse/ocpp/blob/master/examples/v16/central_system.py)).
    BootNotification {
        /// Charge-point id (the WebSocket path segment) that announced itself.
        cp_id: String,
        /// Charge-point vendor identification (`chargePointVendor`).
        vendor: String,
        /// Charge-point model identification (`chargePointModel`).
        model: String,
        /// Charge-point serial number, when the CP supplies one.
        serial_number: Option<String>,
        /// Firmware version, when the CP supplies one.
        firmware_version: Option<String>,
    },
    /// A 2.0.1 charge point announced itself (`BootNotification`), accepted by
    /// the handler. The 2.0.1 twin of [`BootNotification`](Self::BootNotification),
    /// carrying the whole typed request (station identity, modem, boot reason).
    BootNotificationV201 {
        /// Charge point id (the WebSocket path segment).
        cp_id: String,
        /// The accepted request.
        request: Box<ocpp_messages::v201::BootNotificationRequest>,
    },
    /// A 2.0.1 charge point reported a connector status (`StatusNotification`),
    /// accepted by the handler. Its EVSE and connector ids and the
    /// `connectorStatus` are in the request.
    StatusNotificationV201 {
        /// Charge point id (the WebSocket path segment).
        cp_id: String,
        /// The accepted request.
        request: Box<ocpp_messages::v201::StatusNotificationRequest>,
    },
    /// A 2.0.1 charge point reported a transaction event (`TransactionEvent`:
    /// `Started`, `Updated` or `Ended`), accepted by the handler. Carries the
    /// whole request: `eventType`, `seqNo`, `triggerReason`, `transactionInfo`
    /// (id, charging state, stopped reason), the `idToken`, the EVSE and the
    /// meter values, which is what a CSMS builds sessions and CDRs from.
    TransactionEventV201 {
        /// Charge point id (the WebSocket path segment).
        cp_id: String,
        /// The accepted request.
        request: Box<ocpp_messages::v201::TransactionEventRequest>,
    },
    /// A 2.0.1 charge point sent meter values outside a transaction event
    /// (`MeterValues`), accepted by the handler.
    MeterValuesV201 {
        /// Charge point id (the WebSocket path segment).
        cp_id: String,
        /// The accepted request.
        request: Box<ocpp_messages::v201::MeterValuesRequest>,
    },
}

/// Who sent a message to the server: what [`OcppServer`] hands to
/// [`MessageHandler::handle_message_from`] with every frame.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MessageContext {
    /// The transport connection the message arrived on.
    pub connection_id: Uuid,
    /// The charge point id from the connect path `/ocpp/<id>`.
    pub charge_point_id: String,
    /// The WebSocket subprotocol negotiated for the session, e.g. `ocpp1.6`.
    pub sub_protocol: String,
    /// The OCPP version that subprotocol names, when it is one this library
    /// speaks.
    pub ocpp_version: Option<OcppVersion>,
}

impl MessageContext {
    /// The context of a session: its connection, charge point and negotiated
    /// subprotocol (the OCPP version is derived from the subprotocol).
    pub fn new(
        connection_id: Uuid,
        charge_point_id: impl Into<String>,
        sub_protocol: impl Into<String>,
    ) -> Self {
        let sub_protocol = sub_protocol.into();
        Self {
            connection_id,
            charge_point_id: charge_point_id.into(),
            ocpp_version: OcppVersion::from_subprotocol(&sub_protocol),
            sub_protocol,
        }
    }

    /// The dispatcher-level [`CallContext`](ocpp_messages::CallContext) for a
    /// CALL with message id `unique_id` in this session.
    pub fn call_context(&self, unique_id: impl Into<String>) -> ocpp_messages::CallContext {
        let context = ocpp_messages::CallContext::new(unique_id)
            .with_charge_point_id(self.charge_point_id.clone())
            .with_connection_id(self.connection_id);
        match self.ocpp_version {
            Some(version) => context.with_ocpp_version(version),
            None => context,
        }
    }
}

/// Transport trait for sending and receiving messages
#[async_trait::async_trait]
pub trait Transport: Send + Sync {
    /// Send a message
    async fn send_message(&self, message: Message) -> OcppResult<()>;

    /// Close the connection
    async fn close(&self) -> OcppResult<()>;

    /// Get connection state
    fn state(&self) -> ConnectionState;

    /// Get connection ID
    fn connection_id(&self) -> Uuid;
}

/// Message handler trait: what the server and the client hand inbound frames
/// and transport events to.
#[async_trait::async_trait]
pub trait MessageHandler: Send + Sync {
    /// Handle an inbound message and return the frame to answer with, if any.
    async fn handle_message(&self, message: Message) -> OcppResult<Option<Message>>;

    /// Handle an inbound message on the server, knowing which station sent it.
    ///
    /// [`OcppServer`] calls this, never [`handle_message`](Self::handle_message)
    /// directly. The default forwards to `handle_message` and drops the
    /// context; [`DispatchHandler`] overrides it to pass the station and
    /// version to handlers registered with
    /// [`ActionDispatcher::on_with_context`](ocpp_messages::ActionDispatcher::on_with_context),
    /// and [`VersionRouter`] to pick the handler for the session's version.
    async fn handle_message_from(
        &self,
        message: Message,
        context: &MessageContext,
    ) -> OcppResult<Option<Message>> {
        let _ = context;
        self.handle_message(message).await
    }

    /// Handle transport event
    async fn handle_event(&self, event: TransportEvent);
}

/// Connection information
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ConnectionInfo {
    /// Connection ID
    pub id: Uuid,
    /// The peer's network address (on the server, the station's `ip:port`).
    pub remote_addr: String,
    /// Local address
    pub local_addr: String,
    /// Connected timestamp
    pub connected_at: chrono::DateTime<chrono::Utc>,
    /// Last activity timestamp
    pub last_activity: chrono::DateTime<chrono::Utc>,
    /// Sub-protocol used
    pub sub_protocol: Option<String>,
    /// On the server, the charge point id from the connect path.
    pub charge_point_id: Option<String>,
    /// The OCPP version of the negotiated subprotocol, when this library
    /// speaks it.
    pub ocpp_version: Option<OcppVersion>,
}

impl ConnectionInfo {
    /// Create new connection info
    pub fn new(remote_addr: String, local_addr: String) -> Self {
        let now = chrono::Utc::now();
        Self {
            id: Uuid::new_v4(),
            remote_addr,
            local_addr,
            connected_at: now,
            last_activity: now,
            sub_protocol: None,
            charge_point_id: None,
            ocpp_version: None,
        }
    }

    /// Update last activity timestamp
    pub fn update_activity(&mut self) {
        self.last_activity = chrono::Utc::now();
    }

    /// Check if connection is idle
    pub fn is_idle(&self, timeout: Duration) -> bool {
        // Full precision: comparing whole seconds made any window under a
        // second never expire. A `last_activity` in the future (clock step)
        // does not count as idle.
        chrono::Utc::now()
            .signed_duration_since(self.last_activity)
            .to_std()
            .is_ok_and(|idle| idle > timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_transport_config_default() {
        let config = TransportConfig::default();
        assert_eq!(config.max_message_size, 65536);
        assert_eq!(config.connection_timeout, Duration::from_secs(30));
        // Server accepts both spec OCPP-J identifiers by default; `ocpp1.6` is
        // listed first (server-preference order), `ocpp2.0` is not a valid
        // identifier and is absent.
        assert_eq!(config.sub_protocols, vec!["ocpp1.6", "ocpp2.0.1"]);
    }

    #[test]
    fn test_connection_info() {
        let mut info = ConnectionInfo::new(
            "192.168.1.100:12345".to_string(),
            "0.0.0.0:8080".to_string(),
        );

        assert!(!info.id.is_nil());
        assert_eq!(info.remote_addr, "192.168.1.100:12345");

        // Test activity update
        let old_activity = info.last_activity;
        std::thread::sleep(Duration::from_millis(1));
        info.update_activity();
        assert!(info.last_activity > old_activity);

        // Test idle check
        assert!(!info.is_idle(Duration::from_secs(1)));
    }
}
