//! OCPP 1.6J security-extension secure firmware update — the single in-flight
//! `SignedUpdateFirmware`, its revocation list and the pure decisions behind its
//! answer (security whitepaper edition 2, use case L01, messages 5.19–5.22).
//!
//! `SignedUpdateFirmware` is the OCPP 2.0.1 `UpdateFirmware` brought to 1.6J. The
//! CP validates the signing certificate **before** accepting (L01.FR.23) and
//! answers `Accepted`, `Rejected`, `AcceptedCanceled`, `InvalidCertificate` or
//! `RevokedCertificate`. It then reports progress as a stream of
//! `SignedFirmwareStatusNotification`s, each carrying the request's `requestId`
//! (L01.FR.10):
//!
//! ```text
//! [DownloadScheduled]  Downloading → Downloaded → SignatureVerified
//!                      [InstallScheduled]  Installing → Installed
//! ```
//!
//! with `DownloadFailed`, `InvalidSignature` and `InstallationFailed` as the
//! failure end states. `DownloadScheduled` / `InstallScheduled` appear when
//! `retrieveDateTime` / `installDateTime` lie in the future (L01.FR.13/16): the
//! CP then waits for that time before going on.
//!
//! Like the 2.0.1 [`V201FirmwareUpdateStore`](crate::v201_firmware_update::V201FirmwareUpdateStore)
//! the store keeps one rollout in flight at a time: the same `requestId` again is
//! a retry, a different one supersedes the running rollout (`AcceptedCanceled`,
//! L01.FR.26) — unless the rollout has begun installing and can no longer be
//! cancelled, which the CP may answer `Rejected` (L01.FR.27).
//!
//! # No PKI
//!
//! The simulator cannot check a certificate chain or a firmware signature (see
//! [`v16j_certificates`](crate::v16j_certificates)). The signing certificate is
//! judged on its PEM armor and an operator-maintained revocation list
//! ([`V16jSignedFirmwareStore::revoke`]); the firmware signature is "valid" when
//! the request carries a non-empty one (L01 step 5: "a signature is missing
//! entirely" → `InvalidSignature`; whitepaper §6.7 makes the field required, so
//! an empty string is how "missing" is spelled on the wire).

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use ocpp_messages::v16j::SignedUpdateFirmwareRequest;
use ocpp_types::v16j::{FirmwareStatus, UpdateFirmwareStatus};
use tokio::sync::RwLock;
use tokio::task::AbortHandle;

use crate::v16j_certificates::{check_certificate_pem, PemCheck};
use crate::v16j_log_upload::file_transfer_url_supported;

/// The security event a bad signing certificate raises (L01.FR.02).
pub const EVENT_INVALID_FIRMWARE_SIGNING_CERTIFICATE: &str = "InvalidFirmwareSigningCertificate";
/// The security event a bad firmware signature raises (L01.FR.03).
pub const EVENT_INVALID_FIRMWARE_SIGNATURE: &str = "InvalidFirmwareSignature";
/// The (critical) security event announcing a finished update (§8).
pub const EVENT_FIRMWARE_UPDATED: &str = "FirmwareUpdated";

/// The part of a `SignedUpdateFirmware` the asynchronous rollout needs, copied
/// out of the request so the stream carries no reference to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedFirmwarePlan {
    /// When the firmware is to be retrieved; `None` once that moment has come.
    pub retrieve_at: Option<DateTime<Utc>>,
    /// When the firmware is to be installed; `None` for "as soon as possible"
    /// and once that moment has come.
    pub install_at: Option<DateTime<Utc>>,
    /// Whether the request carried a firmware signature (the field is required on
    /// the wire; an empty one means "no signature", whitepaper §6.7).
    pub has_signature: bool,
}

impl SignedFirmwarePlan {
    /// The plan a `request` asks for.
    #[must_use]
    pub fn from_request(request: &SignedUpdateFirmwareRequest) -> Self {
        Self {
            retrieve_at: Some(request.firmware.retrieve_date_time),
            install_at: request.firmware.install_date_time,
            has_signature: !request.firmware.signature.trim().is_empty(),
        }
    }
}

/// How long until `at`, or `None` when `at` is now or in the past (or absent).
#[must_use]
pub fn wait_until(at: Option<DateTime<Utc>>) -> Option<std::time::Duration> {
    at.and_then(|at| (at - Utc::now()).to_std().ok())
        .filter(|d| !d.is_zero())
}

/// What the CP answers to a `SignedUpdateFirmware`, and the security event (if
/// any) the answer raises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedUpdateDecision {
    /// The `SignedUpdateFirmware.conf` status.
    pub status: UpdateFirmwareStatus,
    /// A security event type the CP raises along with the answer (L01.FR.02).
    pub security_event: Option<&'static str>,
}

/// Decide the answer to `request`, in this order (the certificate is validated
/// before the message is accepted, L01.FR.23):
///
/// 1. the signing certificate is not a usable certificate PEM →
///    `InvalidCertificate` (L01.FR.24) and an `InvalidFirmwareSigningCertificate`
///    event;
/// 2. the signing certificate is on the revocation list (`revoked`) →
///    `RevokedCertificate` (L01.FR.25), same event;
/// 3. the firmware `location` is not a supported `ftp/ftps/http/https/sftp` URL,
///    or `installDateTime` lies before `retrieveDateTime` → `Rejected`;
/// 4. a *different* rollout is in flight (`in_flight`): `Rejected` once it is
///    `installing` and can no longer be cancelled (L01.FR.27), otherwise
///    `AcceptedCanceled` (L01.FR.26);
/// 5. otherwise `Accepted` (including a retry of the rollout already running).
///
/// Pure; the request fields are untrusted and only inspected.
#[must_use]
pub fn decide_signed_update(
    request: &SignedUpdateFirmwareRequest,
    in_flight: Option<i32>,
    installing: bool,
    revoked: bool,
) -> SignedUpdateDecision {
    let firmware = &request.firmware;
    let bad_certificate = |status| SignedUpdateDecision {
        status,
        security_event: Some(EVENT_INVALID_FIRMWARE_SIGNING_CERTIFICATE),
    };
    let plain = |status| SignedUpdateDecision {
        status,
        security_event: None,
    };

    if !matches!(
        check_certificate_pem(&firmware.signing_certificate),
        PemCheck::Certificates(_)
    ) {
        return bad_certificate(UpdateFirmwareStatus::InvalidCertificate);
    }
    if revoked {
        return bad_certificate(UpdateFirmwareStatus::RevokedCertificate);
    }
    let install_before_retrieve = firmware
        .install_date_time
        .is_some_and(|install| install < firmware.retrieve_date_time);
    if !file_transfer_url_supported(&firmware.location) || install_before_retrieve {
        return plain(UpdateFirmwareStatus::Rejected);
    }
    match in_flight {
        Some(current) if current != request.request_id => plain(if installing {
            UpdateFirmwareStatus::Rejected
        } else {
            UpdateFirmwareStatus::AcceptedCanceled
        }),
        _ => plain(UpdateFirmwareStatus::Accepted),
    }
}

/// Collapse whitespace so one certificate compares equal however it is wrapped.
fn normalize_pem(pem: &str) -> String {
    pem.split_whitespace().collect()
}

#[derive(Debug)]
struct InFlight {
    request_id: i32,
    /// The timer waiting for `retrieveDateTime` / `installDateTime`, if any.
    timer: Option<AbortHandle>,
}

#[derive(Debug, Default)]
struct State {
    in_flight: Option<InFlight>,
    /// The rollout has begun installing and can no longer be cancelled.
    installing: bool,
    /// The last status sent, with the `requestId` it was sent for.
    last: Option<(FirmwareStatus, Option<i32>)>,
}

/// The body of [`V16jSignedFirmwareStore::begin`], on state the caller has
/// locked.
fn begin_in(state: &mut State, request_id: i32) -> Option<i32> {
    match state.in_flight.take() {
        Some(running) if running.request_id == request_id => {
            state.in_flight = Some(running);
            Some(request_id)
        }
        displaced => {
            if let Some(timer) = displaced.as_ref().and_then(|f| f.timer.as_ref()) {
                timer.abort();
            }
            state.installing = false;
            state.in_flight = Some(InFlight {
                request_id,
                timer: None,
            });
            displaced.map(|f| f.request_id)
        }
    }
}

/// The single secure firmware rollout in flight, the latest status reported and
/// the revocation list of firmware signing certificates.
#[derive(Debug, Default)]
pub struct V16jSignedFirmwareStore {
    state: RwLock<State>,
    revoked: RwLock<HashSet<String>>,
}

impl V16jSignedFirmwareStore {
    /// A new, idle store with no revoked certificate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Put `pem` on the revocation list: later `SignedUpdateFirmware`s signed
    /// with it are answered `RevokedCertificate`.
    pub async fn revoke(&self, pem: &str) {
        self.revoked.write().await.insert(normalize_pem(pem));
    }

    /// Whether `pem` is on the revocation list.
    pub async fn is_revoked(&self, pem: &str) -> bool {
        self.revoked.read().await.contains(&normalize_pem(pem))
    }

    /// The `requestId` of the rollout in flight, or `None` when idle.
    pub async fn in_flight(&self) -> Option<i32> {
        self.state
            .read()
            .await
            .in_flight
            .as_ref()
            .map(|f| f.request_id)
    }

    /// Whether the rollout in flight has begun installing.
    pub async fn is_installing(&self) -> bool {
        self.state.read().await.installing
    }

    /// Make `request_id` the rollout in flight and return the `requestId` it
    /// displaced (`None` from idle). A return equal to `request_id` means the
    /// request is a retry of the rollout already running, which is left alone;
    /// a different displaced rollout has its timer cancelled.
    pub async fn begin(&self, request_id: i32) -> Option<i32> {
        begin_in(&mut *self.state.write().await, request_id)
    }

    /// [`begin`](Self::begin), decided under the same lock as the check that
    /// the rollout in flight has not begun installing: `Err` with the running
    /// `requestId`, and nothing changed, when another rollout is installing
    /// (it can no longer be cancelled).
    pub async fn begin_unless_installing(&self, request_id: i32) -> Result<Option<i32>, i32> {
        let mut state = self.state.write().await;
        match state.in_flight.as_ref() {
            Some(running) if state.installing && running.request_id != request_id => {
                Err(running.request_id)
            }
            _ => Ok(begin_in(&mut state, request_id)),
        }
    }

    /// Whether `request_id` is still the rollout in flight.
    pub async fn is_current(&self, request_id: i32) -> bool {
        self.in_flight().await == Some(request_id)
    }

    /// Remember the timer that will resume rollout `request_id`, so a
    /// supersede or shutdown can cancel it. Cancelled at once if the rollout is
    /// no longer current.
    pub async fn set_timer(&self, request_id: i32, timer: AbortHandle) {
        let mut state = self.state.write().await;
        match state.in_flight.as_mut() {
            Some(f) if f.request_id == request_id => f.timer = Some(timer),
            _ => timer.abort(),
        }
    }

    /// Mark rollout `request_id` as installing (no longer cancellable). `false`
    /// when it is not the rollout in flight.
    pub async fn mark_installing(&self, request_id: i32) -> bool {
        let mut state = self.state.write().await;
        let current = state
            .in_flight
            .as_ref()
            .is_some_and(|f| f.request_id == request_id);
        if current {
            state.installing = true;
        }
        current
    }

    /// Compare-and-clear: return the station to idle **only if** `request_id`
    /// is still the rollout in flight. `false` means a newer rollout took over.
    pub async fn complete(&self, request_id: i32) -> bool {
        let mut state = self.state.write().await;
        if state.in_flight.as_ref().map(|f| f.request_id) == Some(request_id) {
            state.in_flight = None;
            state.installing = false;
            true
        } else {
            false
        }
    }

    /// Cancel every timer and forget the rollout in flight (charge point stop).
    pub async fn abort_all(&self) {
        let mut state = self.state.write().await;
        if let Some(timer) = state.in_flight.as_ref().and_then(|f| f.timer.as_ref()) {
            timer.abort();
        }
        state.in_flight = None;
        state.installing = false;
    }

    /// Retain `status` as the last one sent, for `request_id`.
    pub async fn record_reported(&self, status: FirmwareStatus, request_id: Option<i32>) {
        self.state.write().await.last = Some((status, request_id));
    }

    /// What an `ExtendedTriggerMessage(FirmwareStatusNotification)` reports:
    /// `Idle` — with no `requestId` — if nothing was sent yet or the last status
    /// sent was `Installed` (L01.FR.28); otherwise the last status sent with its
    /// `requestId` (L01.FR.29).
    pub async fn trigger_report(&self) -> (FirmwareStatus, Option<i32>) {
        match self.state.read().await.last {
            None | Some((FirmwareStatus::Installed | FirmwareStatus::Idle, _)) => {
                (FirmwareStatus::Idle, None)
            }
            Some((status, request_id)) => (status, request_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use ocpp_types::v16j::FirmwareType;

    const CERT: &str = "-----BEGIN CERTIFICATE-----\nMIIBkTCB+wIJAKHBfpegPjMCMA0GCSqGSIb3DQEBCwUAMBExDzANBgNVBAMMBnJv\n-----END CERTIFICATE-----";

    fn request(request_id: i32) -> SignedUpdateFirmwareRequest {
        SignedUpdateFirmwareRequest {
            request_id,
            firmware: FirmwareType {
                location: "https://fw.example.test/fw.bin".to_string(),
                retrieve_date_time: Utc::now(),
                signing_certificate: CERT.to_string(),
                install_date_time: None,
                signature: "c2lnbmF0dXJl".to_string(),
            },
            retries: None,
            retry_interval: None,
        }
    }

    fn decide(req: &SignedUpdateFirmwareRequest) -> SignedUpdateDecision {
        decide_signed_update(req, None, false, false)
    }

    #[test]
    fn security_firmware_decision_accepts_a_sound_request() {
        assert_eq!(
            decide(&request(1)),
            SignedUpdateDecision {
                status: UpdateFirmwareStatus::Accepted,
                security_event: None
            }
        );
    }

    #[test]
    fn security_firmware_decision_invalid_certificate_raises_the_event() {
        for bad in [
            "",
            "junk",
            "-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----",
        ] {
            let mut req = request(1);
            req.firmware.signing_certificate = bad.to_string();
            assert_eq!(
                decide(&req),
                SignedUpdateDecision {
                    status: UpdateFirmwareStatus::InvalidCertificate,
                    security_event: Some(EVENT_INVALID_FIRMWARE_SIGNING_CERTIFICATE)
                },
                "{bad:?}"
            );
        }
    }

    #[test]
    fn security_firmware_decision_revoked_certificate_raises_the_event() {
        assert_eq!(
            decide_signed_update(&request(1), None, false, true),
            SignedUpdateDecision {
                status: UpdateFirmwareStatus::RevokedCertificate,
                security_event: Some(EVENT_INVALID_FIRMWARE_SIGNING_CERTIFICATE)
            }
        );
    }

    #[test]
    fn security_firmware_decision_certificate_checks_come_before_the_rest() {
        let mut req = request(1);
        req.firmware.signing_certificate = String::new();
        req.firmware.location = String::new();
        assert_eq!(
            decide_signed_update(&req, Some(9), true, true).status,
            UpdateFirmwareStatus::InvalidCertificate
        );
    }

    #[test]
    fn security_firmware_decision_rejects_an_unusable_request() {
        let mut req = request(1);
        req.firmware.location = "file:///fw.bin".to_string();
        assert_eq!(decide(&req).status, UpdateFirmwareStatus::Rejected);

        let mut req = request(1);
        req.firmware.install_date_time = Some(req.firmware.retrieve_date_time - Duration::hours(1));
        assert_eq!(decide(&req).status, UpdateFirmwareStatus::Rejected);

        req.firmware.install_date_time = Some(req.firmware.retrieve_date_time + Duration::hours(1));
        assert_eq!(decide(&req).status, UpdateFirmwareStatus::Accepted);
    }

    #[test]
    fn security_firmware_decision_supersede_retry_and_uncancellable() {
        let req = request(5);
        assert_eq!(
            decide_signed_update(&req, Some(5), false, false).status,
            UpdateFirmwareStatus::Accepted,
            "a retry of the running rollout"
        );
        assert_eq!(
            decide_signed_update(&req, Some(4), false, false).status,
            UpdateFirmwareStatus::AcceptedCanceled,
            "L01.FR.26"
        );
        assert_eq!(
            decide_signed_update(&req, Some(4), true, false).status,
            UpdateFirmwareStatus::Rejected,
            "L01.FR.27: already installing, cannot cancel"
        );
    }

    #[test]
    fn security_firmware_plan_copies_the_schedule_and_signature_presence() {
        let mut req = request(1);
        let plan = SignedFirmwarePlan::from_request(&req);
        assert_eq!(plan.retrieve_at, Some(req.firmware.retrieve_date_time));
        assert_eq!(plan.install_at, None);
        assert!(plan.has_signature);

        req.firmware.signature = "  ".to_string();
        assert!(!SignedFirmwarePlan::from_request(&req).has_signature);
        req.firmware.signature = String::new();
        assert!(!SignedFirmwarePlan::from_request(&req).has_signature);
    }

    #[test]
    fn security_firmware_wait_until_is_none_for_now_past_or_absent() {
        assert_eq!(wait_until(None), None);
        assert_eq!(wait_until(Some(Utc::now() - Duration::seconds(5))), None);
        let wait = wait_until(Some(Utc::now() + Duration::seconds(60))).expect("future");
        assert!(wait <= std::time::Duration::from_secs(60) && wait.as_secs() >= 58);
    }

    #[tokio::test]
    async fn security_firmware_store_supersede_retry_and_complete() {
        let store = V16jSignedFirmwareStore::new();
        assert_eq!(store.in_flight().await, None);
        assert_eq!(store.begin(1).await, None);
        assert_eq!(store.begin(1).await, Some(1), "a retry displaces itself");
        assert!(store.mark_installing(1).await);
        assert!(store.is_installing().await);
        assert_eq!(
            store.begin_unless_installing(2).await,
            Err(1),
            "an installing rollout cannot be displaced"
        );
        assert_eq!(store.in_flight().await, Some(1), "nothing changed");
        assert_eq!(
            store.begin_unless_installing(1).await,
            Ok(Some(1)),
            "a retry of the installing rollout is still a retry"
        );
        assert_eq!(store.begin(2).await, Some(1));
        assert!(
            !store.is_installing().await,
            "a new rollout starts un-installing"
        );
        assert!(
            !store.mark_installing(1).await,
            "a superseded rollout is not current"
        );
        assert!(!store.complete(1).await);
        assert!(store.complete(2).await);
        assert_eq!(store.in_flight().await, None);
    }

    #[tokio::test]
    async fn security_firmware_store_timer_is_cancelled_on_supersede_and_abort() {
        let store = V16jSignedFirmwareStore::new();
        store.begin(1).await;
        let timer = tokio::spawn(std::future::pending::<()>());
        store.set_timer(1, timer.abort_handle()).await;
        assert_eq!(store.begin(2).await, Some(1));
        assert!(
            timer.await.unwrap_err().is_cancelled(),
            "supersede cancels the timer"
        );

        let timer = tokio::spawn(std::future::pending::<()>());
        store.set_timer(2, timer.abort_handle()).await;
        store.abort_all().await;
        assert!(
            timer.await.unwrap_err().is_cancelled(),
            "stop cancels the timer"
        );
        assert_eq!(store.in_flight().await, None);

        // A timer for a rollout that is not current is cancelled at once.
        let stray = tokio::spawn(std::future::pending::<()>());
        store.set_timer(9, stray.abort_handle()).await;
        assert!(stray.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn security_firmware_store_revocation_ignores_pem_wrapping() {
        let store = V16jSignedFirmwareStore::new();
        assert!(!store.is_revoked(CERT).await);
        store.revoke(CERT).await;
        assert!(store.is_revoked(CERT).await);
        assert!(store.is_revoked(&format!("\n{CERT}\n")).await);
        assert!(
            !store
                .is_revoked("-----BEGIN CERTIFICATE-----\nZZZZ\n-----END CERTIFICATE-----")
                .await
        );
    }

    #[tokio::test]
    async fn security_firmware_store_trigger_report_follows_the_whitepaper() {
        let store = V16jSignedFirmwareStore::new();
        assert_eq!(store.trigger_report().await, (FirmwareStatus::Idle, None));
        store
            .record_reported(FirmwareStatus::Downloading, Some(3))
            .await;
        assert_eq!(
            store.trigger_report().await,
            (FirmwareStatus::Downloading, Some(3)),
            "L01.FR.29"
        );
        store
            .record_reported(FirmwareStatus::InstallationFailed, Some(3))
            .await;
        assert_eq!(
            store.trigger_report().await,
            (FirmwareStatus::InstallationFailed, Some(3)),
            "a failure end state is repeated as is"
        );
        store
            .record_reported(FirmwareStatus::Installed, Some(3))
            .await;
        assert_eq!(
            store.trigger_report().await,
            (FirmwareStatus::Idle, None),
            "L01.FR.28: after Installed, Idle"
        );
    }
}
