//! OCPP 1.6J **Security extension** for the charge point simulator (OCPP 1.6
//! security whitepaper edition 2, "Improved security for OCPP 1.6-J").
//!
//! The extension adds eleven messages to a 1.6J station. This module wires them
//! onto [`ChargePoint`]:
//!
//! | Message | Direction | Behaviour |
//! |---|---|---|
//! | `CertificateSigned` | CSMS → CP | validate the chain, install it as the Charge Point certificate, correlate with a pending `SignCertificate` (A02/A03) |
//! | `InstallCertificate` | CSMS → CP | store a Central System / Manufacturer root (M05) |
//! | `GetInstalledCertificateIds` | CSMS → CP | list the hash data of the roots of one type (M03) |
//! | `DeleteCertificate` | CSMS → CP | remove a root by hash (M04) |
//! | `ExtendedTriggerMessage` | CSMS → CP | send one of 7 messages on demand, then answer from the consumer task |
//! | `GetLog` | CSMS → CP | accept, then stream `LogStatusNotification` (N01) |
//! | `SignedUpdateFirmware` | CSMS → CP | validate the certificate, then stream `SignedFirmwareStatusNotification` (L01) |
//! | `SignCertificate` | CP → CSMS | [`ChargePoint::sign_certificate`] |
//! | `SecurityEventNotification` | CP → CSMS | [`ChargePoint::security_event_notification`] |
//! | `LogStatusNotification` | CP → CSMS | [`ChargePoint::send_log_status_notification`] |
//! | `SignedFirmwareStatusNotification` | CP → CSMS | [`ChargePoint::send_signed_firmware_status_notification`] |
//!
//! The handlers are registered **only on a 1.6J charge point**
//! (`register_handlers`); the CP→CSMS methods return
//! [`OcppError::NotSupported`] on a 2.0.1 one. OCPP 2.0.1 has its own, richer
//! implementation of the same features (`v201_*` modules), which this module
//! reuses where the two protocols agree: the placeholder CSR and the
//! pending-CSR correlation ([`V201PendingCsrStore`]), the certificate hash
//! derivation, the delayed-stream pattern of `GetLog` and firmware updates.
//!
//! # Off the receive path
//!
//! An inbound handler must never await a CSMS round trip: it would block the
//! receive loop that has to deliver the CALLRESULT. Every handler therefore
//! decides, mutates state and answers; anything that must be *sent* afterwards
//! (the `LogStatusNotification` stream, the triggered message, a security event)
//! is queued as a `SecurityCommand` on the same command channel the other
//! side effects use, and sent by the command-consumer task spawned in
//! [`ChargePoint::connect`] once the CALLRESULT is out.
//!
//! # Documented limits of the simulator
//!
//! - **No PKI.** No X.509 is parsed and no chain, signature or validity period
//!   is verified; see [`v16j_certificates`](crate::v16j_certificates).
//! - **No secure channel.** The simulator does not implement security profiles
//!   1–3 on the WebSocket (no TLS client certificate, no `AuthorizationKey`
//!   handling); `SecurityProfile` is not a managed configuration key.
//! - **No reboot.** `InstallRebooting` / `InstallVerificationFailed` /
//!   `DownloadPaused` are never produced by the simulated update.
//! - **Security events are not queued** while the link is down (A04.FR.02): a
//!   [`security_event_notification`](ChargePoint::security_event_notification)
//!   sent offline fails, but the event is still stored in the
//!   [`security_log`](ChargePoint::security_log) (A04.FR.04).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use ocpp_messages::v16j::{
    CertificateSignedRequest, CertificateSignedResponse, DeleteCertificateRequest,
    DeleteCertificateResponse, ExtendedTriggerMessageRequest, ExtendedTriggerMessageResponse,
    GetInstalledCertificateIdsRequest, GetInstalledCertificateIdsResponse, GetLogRequest,
    GetLogResponse, InstallCertificateRequest, InstallCertificateResponse,
    LogStatusNotificationRequest, SecurityEventNotificationRequest, SignCertificateRequest,
    SignedFirmwareStatusNotificationRequest, SignedUpdateFirmwareRequest,
    SignedUpdateFirmwareResponse,
};
use ocpp_messages::ActionDispatcher;
use ocpp_types::v16j::{
    CertificateHashData, CertificateSignedStatus, CertificateUse, FirmwareStatus, GenericStatus,
    GetInstalledCertificatesStatus, LogStatus, MessageTrigger, TriggerMessageStatus,
    UpdateFirmwareStatus, UploadLogStatus,
};
use ocpp_types::{OcppError, OcppResult, OcppVersion};
use tokio::sync::{mpsc, RwLock};
use tracing::{info, warn};

use crate::message_handler::ConfigurationStore;
use crate::v16j_certificates::{
    certificate_signed_status, InstallPolicy, V16jCertificateStore,
    DEFAULT_CERTIFICATE_SIGNED_MAX_CHAIN_SIZE, DEFAULT_CERTIFICATE_STORE_MAX_LENGTH,
};
use crate::v16j_log_upload::{decide_get_log, terminal_status, V16jLogUploadStore};
use crate::v16j_signed_firmware::{
    decide_signed_update, wait_until, SignedFirmwarePlan, V16jSignedFirmwareStore,
    EVENT_FIRMWARE_UPDATED, EVENT_INVALID_FIRMWARE_SIGNATURE,
};
use crate::v201_command;
use crate::v201_pending_csr::{CsrCorrelation, V201PendingCsrStore};
use crate::{
    ChargePoint, FirmwareUpdateOutcome, RemoteCommand, FIRMWARE_UPDATE_STEP_DURATION,
    LOG_UPLOAD_DURATION,
};

/// The security event raised for a rejected `CertificateSigned` (A02.FR.07).
pub const EVENT_INVALID_CHARGE_POINT_CERTIFICATE: &str = "InvalidChargePointCertificate";

/// How many security events the rolling [`security_log`](ChargePoint::security_log)
/// keeps; older ones are dropped first (A04.FR.04 recommends a rolling format).
const SECURITY_LOG_CAPACITY: usize = 500;

/// One entry of the security log (A04.FR.04).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityLogEntry {
    /// When the event happened.
    pub timestamp: DateTime<Utc>,
    /// The security event type (whitepaper §8), e.g. `InvalidFirmwareSignature`.
    pub event_type: String,
    /// Additional technical information.
    pub tech_info: Option<String>,
}

/// The security-extension state of a 1.6J charge point. Idle on a 2.0.1 one.
#[derive(Debug)]
pub(crate) struct V16jSecurityState {
    certificates: V16jCertificateStore,
    log_uploads: V16jLogUploadStore,
    firmware: V16jSignedFirmwareStore,
    security_log: Mutex<VecDeque<SecurityLogEntry>>,
    /// Whether the CSMS link is `wss://`, i.e. a Central System root validates
    /// the live connection (M04.FR.06).
    tls_connection: bool,
}

impl V16jSecurityState {
    /// A fresh state for a station connecting to `central_system_url`.
    pub(crate) fn new(central_system_url: &str) -> Self {
        Self {
            certificates: V16jCertificateStore::new(),
            log_uploads: V16jLogUploadStore::new(),
            firmware: V16jSignedFirmwareStore::new(),
            security_log: Mutex::new(VecDeque::new()),
            tls_connection: central_system_url
                .trim()
                .get(..6)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("wss://")),
        }
    }

    /// Append a security event to the rolling log and return the entry.
    fn log_event(&self, event_type: &str, tech_info: Option<String>) -> SecurityLogEntry {
        let entry = SecurityLogEntry {
            timestamp: Utc::now(),
            event_type: event_type.to_string(),
            tech_info,
        };
        let mut log = self
            .security_log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if log.len() >= SECURITY_LOG_CAPACITY {
            log.pop_front();
        }
        log.push_back(entry.clone());
        entry
    }

    fn security_log(&self) -> Vec<SecurityLogEntry> {
        self.security_log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

/// Which half of a secure firmware rollout a [`SecurityCommand::SignedFirmware`]
/// runs. The split lets each half be postponed to `retrieveDateTime` /
/// `installDateTime` by a timer instead of blocking the consumer task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirmwarePhase {
    /// Download, verify the signature, then (if due) install.
    Download,
    /// Install.
    Install,
}

/// Work a security-extension handler defers to the command-consumer task.
#[derive(Debug, Clone)]
pub(crate) enum SecurityCommand {
    /// Send the message an `ExtendedTriggerMessage` asked for.
    Trigger {
        message: MessageTrigger,
        connector_id: Option<i32>,
    },
    /// Send a `SecurityEventNotification` for an event already in the log.
    SendSecurityEvent(SecurityLogEntry),
    /// Run the `GetLog` upload stream for `request_id`.
    LogUpload { request_id: i32 },
    /// Run one phase of the `SignedUpdateFirmware` rollout for `request_id`.
    SignedFirmware {
        request_id: i32,
        phase: FirmwarePhase,
        plan: SignedFirmwarePlan,
    },
}

/// Decide the `ExtendedTriggerMessage.conf` status for `message` (§5.5, §6.14).
///
/// Six of the seven messages the schema allows are always `Accepted`;
/// `StatusNotification` and `MeterValues` may name a connector, which must exist
/// (`1..=connector_count`, the whitepaper's `connectorId > 0`) or the request is
/// `Rejected`. `connector_id` is ignored for messages that are not
/// connector-specific. `DiagnosticsStatusNotification` is a plain-`TriggerMessage`
/// value that is not part of `MessageTriggerEnumType`: it is `NotImplemented`
/// (reachable only with schema validation off). Pure.
#[must_use]
pub fn extended_trigger_status(
    message: &MessageTrigger,
    connector_id: Option<i32>,
    connector_count: u32,
) -> TriggerMessageStatus {
    match message {
        MessageTrigger::DiagnosticsStatusNotification => TriggerMessageStatus::NotImplemented,
        MessageTrigger::StatusNotification | MessageTrigger::MeterValues => match connector_id {
            Some(id) if !u32::try_from(id).is_ok_and(|id| (1..=connector_count).contains(&id)) => {
                TriggerMessageStatus::Rejected
            }
            _ => TriggerMessageStatus::Accepted,
        },
        MessageTrigger::BootNotification
        | MessageTrigger::Heartbeat
        | MessageTrigger::FirmwareStatusNotification
        | MessageTrigger::LogStatusNotification
        | MessageTrigger::SignChargePointCertificate => TriggerMessageStatus::Accepted,
    }
}

/// Everything the security handlers need, cloned into each handler closure.
#[derive(Clone)]
pub(crate) struct SecurityEnv {
    pub(crate) state: Arc<V16jSecurityState>,
    pub(crate) command_sender: mpsc::UnboundedSender<RemoteCommand>,
    pub(crate) config_store: Arc<RwLock<ConfigurationStore>>,
    pub(crate) pending_csr: Arc<V201PendingCsrStore>,
    pub(crate) connector_count: u32,
}

impl SecurityEnv {
    /// Queue `command` for the consumer task. `false` when the consumer is gone
    /// (the charge point is shutting down).
    fn queue(&self, command: SecurityCommand) -> bool {
        self.command_sender
            .send(RemoteCommand::V16jSecurity(command))
            .is_ok()
    }

    /// Log a security event now and queue its `SecurityEventNotification`.
    fn raise_security_event(&self, event_type: &str, tech_info: Option<String>) {
        let entry = self.state.log_event(event_type, tech_info);
        if !self.queue(SecurityCommand::SendSecurityEvent(entry)) {
            warn!("security event {event_type}: consumer gone, notification not sent");
        }
    }

    async fn config_usize(&self, key: &str, default: usize) -> usize {
        self.config_store
            .read()
            .await
            .get(key)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(default)
    }

    async fn config_bool(&self, key: &str) -> bool {
        self.config_store
            .read()
            .await
            .get(key)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    }

    /// `CertificateSigned` (A02/A03): validate, install, correlate.
    async fn certificate_signed(&self, req: CertificateSignedRequest) -> CertificateSignedResponse {
        let max_chain = self
            .config_usize(
                "CertificateSignedMaxChainSize",
                DEFAULT_CERTIFICATE_SIGNED_MAX_CHAIN_SIZE,
            )
            .await;
        let status = certificate_signed_status(&req.certificate_chain, max_chain);
        match status {
            CertificateSignedStatus::Accepted => {
                self.state
                    .certificates
                    .set_charge_point_certificate(req.certificate_chain)
                    .await;
                match self.pending_csr.correlate_accepted().await {
                    CsrCorrelation::Solicited(marker) => info!(
                        csr_seq = marker.seq,
                        "accepted CertificateSigned correlated to the pending SignCertificate request"
                    ),
                    CsrCorrelation::Unsolicited => info!(
                        "accepted an unsolicited CertificateSigned (no SignCertificate pending)"
                    ),
                }
            }
            CertificateSignedStatus::Rejected => {
                // A02.FR.07: discard the certificate and trigger the event. A
                // rejected chain leaves a pending CSR outstanding.
                self.raise_security_event(
                    EVENT_INVALID_CHARGE_POINT_CERTIFICATE,
                    Some("CertificateSigned chain rejected".to_string()),
                );
            }
        }
        CertificateSignedResponse { status }
    }

    async fn install_certificate(
        &self,
        req: InstallCertificateRequest,
    ) -> InstallCertificateResponse {
        let policy = InstallPolicy {
            max_length: self
                .config_usize(
                    "CertificateStoreMaxLength",
                    DEFAULT_CERTIFICATE_STORE_MAX_LENGTH,
                )
                .await,
            additional_root_check: self.config_bool("AdditionalRootCertificateCheck").await,
        };
        let status = self
            .state
            .certificates
            .install(req.certificate_type, &req.certificate, policy)
            .await;
        InstallCertificateResponse { status }
    }

    async fn get_installed_certificate_ids(
        &self,
        req: GetInstalledCertificateIdsRequest,
    ) -> GetInstalledCertificateIdsResponse {
        let hashes = self.state.certificates.hashes(req.certificate_type).await;
        if hashes.is_empty() {
            GetInstalledCertificateIdsResponse {
                status: GetInstalledCertificatesStatus::NotFound,
                certificate_hash_data: None,
            }
        } else {
            GetInstalledCertificateIdsResponse {
                status: GetInstalledCertificatesStatus::Accepted,
                certificate_hash_data: Some(hashes),
            }
        }
    }

    async fn delete_certificate(&self, req: DeleteCertificateRequest) -> DeleteCertificateResponse {
        let status = self
            .state
            .certificates
            .delete(&req.certificate_hash_data, self.state.tls_connection)
            .await;
        DeleteCertificateResponse { status }
    }

    fn extended_trigger_message(
        &self,
        req: ExtendedTriggerMessageRequest,
    ) -> ExtendedTriggerMessageResponse {
        let mut status = extended_trigger_status(
            &req.requested_message,
            req.connector_id,
            self.connector_count,
        );
        if status == TriggerMessageStatus::Accepted
            && !self.queue(SecurityCommand::Trigger {
                message: req.requested_message,
                connector_id: req.connector_id,
            })
        {
            // The consumer is gone (shutting down): honest `Rejected`, not
            // accept-and-drop.
            status = TriggerMessageStatus::Rejected;
        }
        ExtendedTriggerMessageResponse { status }
    }

    async fn get_log(&self, req: GetLogRequest) -> GetLogResponse {
        let uploads = &self.state.log_uploads;
        let (status, filename) = decide_get_log(&req, uploads.in_flight().await);
        if status == LogStatus::Rejected {
            return GetLogResponse {
                status,
                filename: None,
            };
        }
        // A retry of the running upload (`displaced == this id`) starts no
        // second stream; a fresh start or a supersede does.
        let displaced = uploads.begin(req.request_id).await;
        if displaced != Some(req.request_id)
            && !self.queue(SecurityCommand::LogUpload {
                request_id: req.request_id,
            })
        {
            uploads.complete(req.request_id).await;
            return GetLogResponse {
                status: LogStatus::Rejected,
                filename: None,
            };
        }
        GetLogResponse { status, filename }
    }

    async fn signed_update_firmware(
        &self,
        req: SignedUpdateFirmwareRequest,
    ) -> SignedUpdateFirmwareResponse {
        let firmware = &self.state.firmware;
        let decision = decide_signed_update(
            &req,
            firmware.in_flight().await,
            firmware.is_installing().await,
            firmware.is_revoked(&req.firmware.signing_certificate).await,
        );
        if let Some(event) = decision.security_event {
            self.raise_security_event(
                event,
                Some(format!("SignedUpdateFirmware requestId={}", req.request_id)),
            );
        }
        let accepted = matches!(
            decision.status,
            UpdateFirmwareStatus::Accepted | UpdateFirmwareStatus::AcceptedCanceled
        );
        if accepted {
            // `begin` cancels a displaced rollout's timer. A retry of the
            // running rollout (`displaced == this id`) starts no second stream.
            // The check that the running rollout is not installing is repeated
            // under the store's lock: it may have begun since the decision.
            let displaced = match firmware.begin_unless_installing(req.request_id).await {
                Ok(displaced) => displaced,
                Err(_installing) => {
                    return SignedUpdateFirmwareResponse {
                        status: UpdateFirmwareStatus::Rejected,
                    };
                }
            };
            if displaced != Some(req.request_id)
                && !self.queue(SecurityCommand::SignedFirmware {
                    request_id: req.request_id,
                    phase: FirmwarePhase::Download,
                    plan: SignedFirmwarePlan::from_request(&req),
                })
            {
                firmware.complete(req.request_id).await;
                return SignedUpdateFirmwareResponse {
                    status: UpdateFirmwareStatus::Rejected,
                };
            }
        }
        SignedUpdateFirmwareResponse {
            status: decision.status,
        }
    }
}

/// Register the seven CSMS → CP security-extension handlers on `d`. Called once
/// from [`ChargePoint::new`], for a 1.6J charge point only: 2.0.1 has its own
/// handlers for the actions the two protocols share (`CertificateSigned`,
/// `InstallCertificate`, ...), and no `ExtendedTriggerMessage` /
/// `SignedUpdateFirmware` at all.
pub(crate) fn register_handlers(d: &mut ActionDispatcher, env: &SecurityEnv) {
    macro_rules! register {
        ($request:ty, async $method:ident) => {{
            let env = env.clone();
            d.on(move |req: $request| {
                let env = env.clone();
                async move { Ok(env.$method(req).await) }
            });
        }};
        ($request:ty, sync $method:ident) => {{
            let env = env.clone();
            d.on(move |req: $request| {
                let env = env.clone();
                async move { Ok(env.$method(req)) }
            });
        }};
    }
    register!(CertificateSignedRequest, async certificate_signed);
    register!(InstallCertificateRequest, async install_certificate);
    register!(
        GetInstalledCertificateIdsRequest,
        async get_installed_certificate_ids
    );
    register!(DeleteCertificateRequest, async delete_certificate);
    register!(ExtendedTriggerMessageRequest, sync extended_trigger_message);
    register!(GetLogRequest, async get_log);
    register!(SignedUpdateFirmwareRequest, async signed_update_firmware);
}

impl ChargePoint {
    /// Refuse a security-extension message on a charge point that is not 1.6J.
    fn require_v16j(&self, message: &str) -> OcppResult<()> {
        if self.config.protocol_version == OcppVersion::V16J {
            Ok(())
        } else {
            Err(OcppError::NotSupported {
                feature: format!(
                    "{message} is an OCPP 1.6J security-extension message; \
                     not available on a 2.0.1 station"
                ),
            })
        }
    }

    /// Ask the CSMS to sign a new Charge Point certificate: send a
    /// `SignCertificate.req` carrying a CSR (security whitepaper A02/A03).
    ///
    /// The CSR is the opaque PEM placeholder of
    /// [`v201_placeholder_csr`](crate::v201_command::v201_placeholder_csr) — the
    /// simulator has no key pair, so a real CA would refuse it (it also does not
    /// put the `CpoName` configuration key into the subject, A02.FR.13). When the
    /// CSMS answers `Accepted` the request is recorded as pending (see
    /// [`pending_csr`](Self::pending_csr)); the signed chain is expected later in
    /// a `CertificateSigned` CALL, which clears it. A `Rejected` answer is a
    /// valid protocol outcome and starts no wait.
    ///
    /// Called from application code, or by the CP itself for an
    /// `ExtendedTriggerMessage(SignChargePointCertificate)`.
    ///
    /// # Errors
    /// [`OcppError::NotSupported`] on a 2.0.1 charge point (use
    /// [`request_sign_certificate`](Self::request_sign_certificate) there);
    /// transport, timeout, CALLERROR and schema errors as for
    /// [`call`](Self::call).
    pub async fn sign_certificate(&self) -> OcppResult<GenericStatus> {
        self.require_v16j("SignCertificate")?;
        let response = self
            .call(SignCertificateRequest {
                csr: v201_command::v201_placeholder_csr(),
            })
            .await?;
        if response.status == GenericStatus::Accepted {
            let marker = self.v201_pending_csr.record(None).await;
            info!(
                csr_seq = marker.seq,
                "SignCertificate accepted; awaiting the paired CertificateSigned"
            );
        }
        Ok(response.status)
    }

    /// Report a security event to the CSMS with a `SecurityEventNotification.req`
    /// (security whitepaper A04, §8 lists the event types).
    ///
    /// The event is appended to the [`security_log`](Self::security_log) first
    /// (A04.FR.04), whether or not the CSMS can be reached. `event_type` is at
    /// most 50 and `tech_info` at most 255 characters on the wire; longer values
    /// are refused locally with a schema violation (the event is still logged).
    ///
    /// # Errors
    /// [`OcppError::NotSupported`] on a 2.0.1 charge point; transport, timeout,
    /// CALLERROR and schema errors as for [`call`](Self::call).
    pub async fn security_event_notification(
        &self,
        event_type: impl Into<String>,
        tech_info: Option<String>,
    ) -> OcppResult<()> {
        self.require_v16j("SecurityEventNotification")?;
        let event_type = event_type.into();
        let entry = self.v16j_security.log_event(&event_type, tech_info);
        self.call(SecurityEventNotificationRequest {
            event_type: entry.event_type,
            timestamp: entry.timestamp,
            tech_info: entry.tech_info,
        })
        .await
        .map(|_| ())
    }

    /// Send a `LogStatusNotification.req` on its own (N01). `request_id` is the
    /// `requestId` of the `GetLog` the status belongs to; it may be omitted only
    /// for an `Idle` report made while no upload is ongoing (N01.FR.12). The
    /// status is remembered as the latest reported for that upload.
    ///
    /// The CP sends the `Uploading` → `Uploaded` stream of an accepted `GetLog`
    /// by itself; this is for driving a CSMS with arbitrary statuses.
    ///
    /// # Errors
    /// [`OcppError::NotSupported`] on a 2.0.1 charge point (its message is
    /// `LogStatusNotification` of the 2.0.1 type); transport, timeout, CALLERROR
    /// and schema errors as for [`call`](Self::call).
    pub async fn send_log_status_notification(
        &self,
        status: UploadLogStatus,
        request_id: Option<i32>,
    ) -> OcppResult<()> {
        self.require_v16j("LogStatusNotification")?;
        if let Some(id) = request_id {
            self.v16j_security
                .log_uploads
                .record_reported(status, id)
                .await;
        }
        self.call(LogStatusNotificationRequest { status, request_id })
            .await
            .map(|_| ())
    }

    /// Send a `SignedFirmwareStatusNotification.req` on its own (L01).
    /// `request_id` is the `requestId` of the `SignedUpdateFirmware` the status
    /// belongs to; it may be omitted only for an `Idle` report made while no
    /// update is ongoing (L01.FR.21). The status is remembered as the last one
    /// sent, which is what an `ExtendedTriggerMessage(FirmwareStatusNotification)`
    /// repeats.
    ///
    /// The CP sends the whole stream of an accepted `SignedUpdateFirmware` by
    /// itself; this is for driving a CSMS with arbitrary statuses.
    ///
    /// # Errors
    /// [`OcppError::NotSupported`] on a 2.0.1 charge point; transport, timeout,
    /// CALLERROR and schema errors as for [`call`](Self::call).
    pub async fn send_signed_firmware_status_notification(
        &self,
        status: FirmwareStatus,
        request_id: Option<i32>,
    ) -> OcppResult<()> {
        self.require_v16j("SignedFirmwareStatusNotification")?;
        self.v16j_security
            .firmware
            .record_reported(status, request_id)
            .await;
        self.call(SignedFirmwareStatusNotificationRequest { status, request_id })
            .await
            .map(|_| ())
    }

    /// The security log (A04.FR.04), oldest event first: every event the CP
    /// raised or was asked to report, capped at the 500 most recent. Empty on a
    /// 2.0.1 charge point.
    #[must_use]
    pub fn security_log(&self) -> Vec<SecurityLogEntry> {
        self.v16j_security.security_log()
    }

    /// The hash data of the root certificates installed under `certificate_use`
    /// by `InstallCertificate`, oldest first — what a
    /// `GetInstalledCertificateIds` reports. Empty on a 2.0.1 charge point.
    pub async fn installed_root_certificates(
        &self,
        certificate_use: CertificateUse,
    ) -> Vec<CertificateHashData> {
        self.v16j_security
            .certificates
            .hashes(certificate_use)
            .await
    }

    /// The CA-signed chain currently installed as this station's own
    /// certificate by an accepted `CertificateSigned`, if any. `None` on a 2.0.1
    /// charge point.
    pub async fn charge_point_certificate(&self) -> Option<String> {
        self.v16j_security
            .certificates
            .charge_point_certificate()
            .await
    }

    /// Put a firmware signing certificate on the station's revocation list: a
    /// later `SignedUpdateFirmware` signed with it is answered
    /// `RevokedCertificate` (L01.FR.25). The simulator has no CRL or OCSP, so
    /// this is how a test or an operator revokes one.
    pub async fn revoke_firmware_signing_certificate(&self, pem: &str) {
        self.v16j_security.firmware.revoke(pem).await;
    }

    /// Cancel the timers of a postponed firmware rollout. Called by
    /// [`stop`](Self::stop).
    pub(crate) async fn abort_v16j_security_tasks(&self) {
        self.v16j_security.firmware.abort_all().await;
    }

    /// Run one deferred security-extension command. Called only from the
    /// command-consumer task, never from an inbound handler.
    pub(crate) async fn run_v16j_security_command(&self, command: SecurityCommand) {
        match command {
            SecurityCommand::Trigger {
                message,
                connector_id,
            } => self.run_extended_trigger(message, connector_id).await,
            SecurityCommand::SendSecurityEvent(entry) => self.send_security_event(entry).await,
            SecurityCommand::LogUpload { request_id } => self.run_log_upload(request_id).await,
            SecurityCommand::SignedFirmware {
                request_id,
                phase,
                plan,
            } => self.run_signed_firmware(request_id, phase, plan).await,
        }
    }

    /// Send the `SecurityEventNotification` for an event already in the log.
    /// Best effort: a failure is logged, not propagated.
    async fn send_security_event(&self, entry: SecurityLogEntry) {
        let event_type = entry.event_type.clone();
        if let Err(e) = self
            .call(SecurityEventNotificationRequest {
                event_type: entry.event_type,
                timestamp: entry.timestamp,
                tech_info: entry.tech_info,
            })
            .await
        {
            warn!("SecurityEventNotification({event_type}): send failed: {e}");
        }
    }

    /// Log a security event and send it at once (consumer-task context).
    async fn raise_security_event_now(&self, event_type: &str, tech_info: Option<String>) {
        let entry = self.v16j_security.log_event(event_type, tech_info);
        self.send_security_event(entry).await;
    }

    /// Send what an `ExtendedTriggerMessage` asked for (§6.14).
    async fn run_extended_trigger(&self, message: MessageTrigger, connector_id: Option<i32>) {
        match message {
            MessageTrigger::BootNotification
            | MessageTrigger::Heartbeat
            | MessageTrigger::StatusNotification
            | MessageTrigger::MeterValues => {
                self.send_triggered_message(message, connector_id).await;
            }
            MessageTrigger::LogStatusNotification => {
                let (status, request_id) = self.v16j_security.log_uploads.trigger_report().await;
                if let Err(e) = self
                    .call(LogStatusNotificationRequest { status, request_id })
                    .await
                {
                    warn!("ExtendedTriggerMessage(LogStatusNotification): send failed: {e}");
                }
            }
            MessageTrigger::FirmwareStatusNotification => {
                let (status, request_id) = self.v16j_security.firmware.trigger_report().await;
                if let Err(e) = self
                    .call(SignedFirmwareStatusNotificationRequest { status, request_id })
                    .await
                {
                    warn!("ExtendedTriggerMessage(FirmwareStatusNotification): send failed: {e}");
                }
            }
            MessageTrigger::SignChargePointCertificate => {
                if let Err(e) = self.sign_certificate().await {
                    warn!("ExtendedTriggerMessage(SignChargePointCertificate): {e}");
                }
            }
            MessageTrigger::DiagnosticsStatusNotification => {
                // Not part of `MessageTriggerEnumType`; the handler answers
                // `NotImplemented` and never queues it.
                warn!("ExtendedTriggerMessage(DiagnosticsStatusNotification): not applicable");
            }
        }
    }

    /// Send one `LogStatusNotification` of the upload `request_id` and remember
    /// it as the latest status. Best effort.
    async fn emit_log_status(&self, status: UploadLogStatus, request_id: i32) {
        self.v16j_security
            .log_uploads
            .record_reported(status, request_id)
            .await;
        if let Err(e) = self
            .call(LogStatusNotificationRequest {
                status,
                request_id: Some(request_id),
            })
            .await
        {
            warn!("GetLog: LogStatusNotification({status:?}) for request {request_id}: {e}");
        }
    }

    /// Run the simulated upload of an accepted `GetLog` (N01): `Uploading`, a
    /// short wait, then `Uploaded` — or `UploadFailure` under the opt-in
    /// [`log_upload_should_fail`](crate::ChargePointConfig::log_upload_should_fail).
    /// An upload superseded by a newer `GetLog` while it ran reports no terminal
    /// status: `UploadLogStatus` has no "cancelled" value.
    async fn run_log_upload(&self, request_id: i32) {
        let uploads = &self.v16j_security.log_uploads;
        if !uploads.is_current(request_id).await {
            return;
        }
        self.emit_log_status(UploadLogStatus::Uploading, request_id)
            .await;
        tokio::time::sleep(LOG_UPLOAD_DURATION).await;
        if uploads.complete(request_id).await {
            self.emit_log_status(
                terminal_status(self.config.log_upload_should_fail),
                request_id,
            )
            .await;
        }
    }

    /// Send one `SignedFirmwareStatusNotification` of rollout `request_id` and
    /// remember it as the last status sent. Best effort.
    async fn emit_signed_firmware_status(&self, status: FirmwareStatus, request_id: i32) {
        self.v16j_security
            .firmware
            .record_reported(status, Some(request_id))
            .await;
        if let Err(e) = self
            .call(SignedFirmwareStatusNotificationRequest {
                status,
                request_id: Some(request_id),
            })
            .await
        {
            warn!(
                "SignedUpdateFirmware: SignedFirmwareStatusNotification({status:?}) \
                 for request {request_id}: {e}"
            );
        }
    }

    /// Emit an intermediate status of rollout `request_id`, but only while it is
    /// still the rollout in flight (a supersede silences the old stream).
    /// Returns whether the rollout is still current.
    async fn signed_firmware_step(&self, status: FirmwareStatus, request_id: i32) -> bool {
        if !self.v16j_security.firmware.is_current(request_id).await {
            return false;
        }
        self.emit_signed_firmware_status(status, request_id).await;
        true
    }

    /// End rollout `request_id` with the failure or success end state `status`.
    async fn signed_firmware_finish(&self, status: FirmwareStatus, request_id: i32) {
        if self.v16j_security.firmware.complete(request_id).await {
            self.emit_signed_firmware_status(status, request_id).await;
        }
    }

    /// Resume rollout `request_id` at `phase` after `wait`, by queueing the
    /// command again then — the consumer task is never blocked on the wait.
    async fn schedule_signed_firmware(
        &self,
        request_id: i32,
        wait: Duration,
        phase: FirmwarePhase,
        plan: SignedFirmwarePlan,
    ) {
        let sender = self.command_sender.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            // A gone consumer (the CP stopped) is fine: nothing to resume.
            let _ = sender.send(RemoteCommand::V16jSecurity(
                SecurityCommand::SignedFirmware {
                    request_id,
                    phase,
                    plan,
                },
            ));
        });
        self.v16j_security
            .firmware
            .set_timer(request_id, timer.abort_handle())
            .await;
    }

    /// Run one phase of an accepted `SignedUpdateFirmware` (L01).
    async fn run_signed_firmware(
        &self,
        request_id: i32,
        phase: FirmwarePhase,
        plan: SignedFirmwarePlan,
    ) {
        if !self.v16j_security.firmware.is_current(request_id).await {
            return;
        }
        match phase {
            FirmwarePhase::Download => self.signed_firmware_download(request_id, plan).await,
            FirmwarePhase::Install => self.signed_firmware_install(request_id).await,
        }
    }

    /// The download half: wait for `retrieveDateTime` (`DownloadScheduled`),
    /// `Downloading` → `Downloaded` → `SignatureVerified`, then hand over to the
    /// install half, itself postponed to `installDateTime` (`InstallScheduled`).
    /// A failed download, a missing signature (`InvalidSignature` and an
    /// `InvalidFirmwareSignature` security event) end the rollout.
    async fn signed_firmware_download(&self, request_id: i32, mut plan: SignedFirmwarePlan) {
        if let Some(wait) = wait_until(plan.retrieve_at) {
            if self
                .signed_firmware_step(FirmwareStatus::DownloadScheduled, request_id)
                .await
            {
                plan.retrieve_at = None;
                self.schedule_signed_firmware(request_id, wait, FirmwarePhase::Download, plan)
                    .await;
            }
            return;
        }

        if !self
            .signed_firmware_step(FirmwareStatus::Downloading, request_id)
            .await
        {
            return;
        }
        tokio::time::sleep(FIRMWARE_UPDATE_STEP_DURATION).await;
        if self.config.firmware_update_outcome == FirmwareUpdateOutcome::DownloadFailed {
            self.signed_firmware_finish(FirmwareStatus::DownloadFailed, request_id)
                .await;
            return;
        }

        if !self
            .signed_firmware_step(FirmwareStatus::Downloaded, request_id)
            .await
        {
            return;
        }
        tokio::time::sleep(FIRMWARE_UPDATE_STEP_DURATION).await;
        if !plan.has_signature {
            // L01 step 5 / L01.FR.03: "a signature is missing entirely".
            self.signed_firmware_finish(FirmwareStatus::InvalidSignature, request_id)
                .await;
            self.raise_security_event_now(
                EVENT_INVALID_FIRMWARE_SIGNATURE,
                Some(format!("SignedUpdateFirmware requestId={request_id}")),
            )
            .await;
            return;
        }

        if !self
            .signed_firmware_step(FirmwareStatus::SignatureVerified, request_id)
            .await
        {
            return;
        }
        if let Some(wait) = wait_until(plan.install_at) {
            if self
                .signed_firmware_step(FirmwareStatus::InstallScheduled, request_id)
                .await
            {
                plan.install_at = None;
                self.schedule_signed_firmware(request_id, wait, FirmwarePhase::Install, plan)
                    .await;
            }
            return;
        }
        self.signed_firmware_install(request_id).await;
    }

    /// The install half: `Installing`, then `Installed` (with the critical
    /// `FirmwareUpdated` security event) or `InstallationFailed`. From
    /// `Installing` on the rollout can no longer be cancelled.
    async fn signed_firmware_install(&self, request_id: i32) {
        if !self
            .v16j_security
            .firmware
            .mark_installing(request_id)
            .await
        {
            return;
        }
        self.emit_signed_firmware_status(FirmwareStatus::Installing, request_id)
            .await;
        tokio::time::sleep(FIRMWARE_UPDATE_STEP_DURATION).await;
        if self.config.firmware_update_outcome == FirmwareUpdateOutcome::InstallationFailed {
            self.signed_firmware_finish(FirmwareStatus::InstallationFailed, request_id)
                .await;
            return;
        }
        self.signed_firmware_finish(FirmwareStatus::Installed, request_id)
            .await;
        self.raise_security_event_now(
            EVENT_FIRMWARE_UPDATED,
            Some(format!("requestId={request_id}")),
        )
        .await;
    }
}

#[cfg(test)]
mod tests;
