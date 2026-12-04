//! OCPP 1.6J security-extension log upload — the single in-flight `GetLog` and
//! the pure decisions behind its answer (security whitepaper edition 2, use case
//! N01, messages 5.9, 5.10, 5.13).
//!
//! `GetLog` asks the Charge Point to upload a diagnostics or security log to a
//! URL. The CP answers synchronously (`Accepted`, `Rejected` or
//! `AcceptedCanceled`, with the file name it will produce) and then reports the
//! upload asynchronously as a stream of `LogStatusNotification`s, every one
//! carrying the `requestId` of the `GetLog` that started it (N01.FR.07).
//!
//! A station uploads one log at a time (N01.FR.11), so [`V16jLogUploadStore`]
//! remembers the `requestId` in flight:
//!
//! - nothing in flight → a fresh upload starts (`Accepted`);
//! - the same `requestId` again → a retry: the same answer, no second upload;
//! - a different `requestId` → the new request supersedes the running upload
//!   (`AcceptedCanceled`). The 1.6J `UploadLogStatus` enum has no "canceled"
//!   value, so the superseded upload simply goes quiet.
//!
//! This is the 1.6J sibling of the OCPP 2.0.1
//! [`V201LogUploadStore`](crate::v201_log_upload::V201LogUploadStore).

use ocpp_messages::v16j::GetLogRequest;
use ocpp_types::v16j::{LogStatus, LogType, UploadLogStatus};
use tokio::sync::RwLock;

/// File transfer protocols the simulator accepts in a URL it is told to upload
/// to or download from (the `SupportedFileTransferProtocols` of the whitepaper's
/// N01 and L01 remarks).
const SUPPORTED_SCHEMES: [&str; 5] = ["ftp", "ftps", "http", "https", "sftp"];

/// Whether `url` names a location the simulator can talk to: a non-empty
/// `scheme://rest` URL with one of `ftp`, `ftps`, `http`, `https` or `sftp`. The simulator never
/// opens the URL — it only refuses ones no real station could use. Untrusted
/// input: only inspected, never parsed into anything that can panic.
#[must_use]
pub fn file_transfer_url_supported(url: &str) -> bool {
    let Some((scheme, rest)) = url.trim().split_once("://") else {
        return false;
    };
    !rest.is_empty()
        && SUPPORTED_SCHEMES
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
}

/// The deterministic name of the log file a `GetLog` upload produces, e.g.
/// `security_42.log`. The longest spelling (`diagnostics_-2147483648.log`, an
/// `i32::MIN` request id) is 27 characters, well inside the schema's 255.
#[must_use]
pub fn log_filename(log_type: LogType, request_id: i32) -> String {
    let kind = match log_type {
        LogType::DiagnosticsLog => "diagnostics",
        LogType::SecurityLog => "security",
    };
    format!("{kind}_{request_id}.log")
}

/// Decide the `GetLog.conf` for `request` given the `requestId` of any upload
/// already in flight. Returns the status and, for an accept, the file name.
///
/// - the upload location is not a supported `ftp/ftps/http/https/sftp` URL, or
///   the timestamp range is empty (`oldestTimestamp` after `latestTimestamp`) →
///   `Rejected`, no file name: there is no log to upload (N01.FR.01 applies only
///   "if the requested log information is available");
/// - nothing in flight, or the same `requestId` (a retry) → `Accepted`;
/// - another `requestId` in flight → `AcceptedCanceled` (N01.FR.11).
///
/// Both log types are always available: the simulator keeps a diagnostics log
/// and the security log. Pure; no wire value (including `i32::MIN`/`MAX`) can
/// panic it.
#[must_use]
pub fn decide_get_log(
    request: &GetLogRequest,
    in_flight: Option<i32>,
) -> (LogStatus, Option<String>) {
    let range_empty = matches!(
        (request.log.oldest_timestamp, request.log.latest_timestamp),
        (Some(oldest), Some(latest)) if oldest > latest
    );
    if !file_transfer_url_supported(&request.log.remote_location) || range_empty {
        return (LogStatus::Rejected, None);
    }
    let status = match in_flight {
        Some(current) if current != request.request_id => LogStatus::AcceptedCanceled,
        _ => LogStatus::Accepted,
    };
    (
        status,
        Some(log_filename(request.log_type, request.request_id)),
    )
}

/// The status a simulated upload settles on: `UploadFailure` under the opt-in
/// [`log_upload_should_fail`](crate::ChargePointConfig::log_upload_should_fail)
/// fault injection, `Uploaded` otherwise (N01.FR.09/10).
#[must_use]
pub fn terminal_status(should_fail: bool) -> UploadLogStatus {
    if should_fail {
        UploadLogStatus::UploadFailure
    } else {
        UploadLogStatus::Uploaded
    }
}

#[derive(Debug, Default)]
struct State {
    /// The `requestId` of the upload in flight, `None` when idle.
    in_flight: Option<i32>,
    /// The last status reported, with the `requestId` it was reported for.
    last: Option<(UploadLogStatus, i32)>,
}

/// Tracks the single `GetLog` upload in flight, and the latest status reported
/// for it so a `LogStatusNotification` trigger can repeat it.
#[derive(Debug, Default)]
pub struct V16jLogUploadStore {
    state: RwLock<State>,
}

impl V16jLogUploadStore {
    /// A new, idle store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The `requestId` of the upload in flight, or `None` when idle.
    pub async fn in_flight(&self) -> Option<i32> {
        self.state.read().await.in_flight
    }

    /// Make `request_id` the upload in flight and return the `requestId` it
    /// displaced (`None` from idle). A return equal to `request_id` means the
    /// request is a retry of the upload already running.
    pub async fn begin(&self, request_id: i32) -> Option<i32> {
        self.state.write().await.in_flight.replace(request_id)
    }

    /// Whether `request_id` is still the upload in flight (it was not superseded).
    pub async fn is_current(&self, request_id: i32) -> bool {
        self.state.read().await.in_flight == Some(request_id)
    }

    /// Compare-and-clear: return the station to idle **only if** `request_id` is
    /// still the upload in flight. `true` means it was; `false` means a newer
    /// `GetLog` took over and the store is left to it.
    pub async fn complete(&self, request_id: i32) -> bool {
        let mut state = self.state.write().await;
        if state.in_flight == Some(request_id) {
            state.in_flight = None;
            true
        } else {
            false
        }
    }

    /// Retain `status` as the latest reported for `request_id`.
    pub async fn record_reported(&self, status: UploadLogStatus, request_id: i32) {
        self.state.write().await.last = Some((status, request_id));
    }

    /// What an `ExtendedTriggerMessage(LogStatusNotification)` reports (N01.FR.12):
    /// while an upload is ongoing, its latest status with its `requestId`
    /// (`Uploading` if nothing was reported yet); otherwise `Idle` with no
    /// `requestId` — the CP "returns to Idle status" once an upload ends.
    pub async fn trigger_report(&self) -> (UploadLogStatus, Option<i32>) {
        let state = self.state.read().await;
        match state.in_flight {
            Some(id) => {
                let status = match state.last {
                    Some((status, last_id)) if last_id == id => status,
                    _ => UploadLogStatus::Uploading,
                };
                (status, Some(id))
            }
            None => (UploadLogStatus::Idle, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use ocpp_types::v16j::LogParameters;

    fn request(location: &str, request_id: i32) -> GetLogRequest {
        GetLogRequest {
            log_type: LogType::SecurityLog,
            request_id,
            log: LogParameters {
                remote_location: location.to_string(),
                oldest_timestamp: None,
                latest_timestamp: None,
            },
            retries: None,
            retry_interval: None,
        }
    }

    #[test]
    fn security_log_url_support_covers_the_whitepaper_protocols() {
        for ok in [
            "ftp://h/p",
            "FTPS://h",
            "http://h",
            "https://h/x?y",
            "sftp://u:p@h:22/p",
        ] {
            assert!(file_transfer_url_supported(ok), "{ok}");
        }
        for bad in [
            "",
            "ftp://",
            "file:///etc/passwd",
            "h/p",
            "gopher://h",
            "://h",
        ] {
            assert!(!file_transfer_url_supported(bad), "{bad}");
        }
    }

    #[test]
    fn security_log_filename_is_deterministic_and_bounded() {
        assert_eq!(log_filename(LogType::SecurityLog, 42), "security_42.log");
        assert_eq!(
            log_filename(LogType::DiagnosticsLog, 7),
            "diagnostics_7.log"
        );
        assert!(log_filename(LogType::DiagnosticsLog, i32::MIN).len() <= 255);
    }

    #[test]
    fn security_log_decision_accepts_retries_and_cancels_a_different_upload() {
        let req = request("ftp://example.test/logs", 5);
        assert_eq!(
            decide_get_log(&req, None),
            (LogStatus::Accepted, Some("security_5.log".to_string()))
        );
        assert_eq!(
            decide_get_log(&req, Some(5)).0,
            LogStatus::Accepted,
            "a retry of the running upload is not a cancel"
        );
        assert_eq!(
            decide_get_log(&req, Some(4)).0,
            LogStatus::AcceptedCanceled,
            "N01.FR.11"
        );
    }

    #[test]
    fn security_log_decision_rejects_an_unusable_request() {
        assert_eq!(
            decide_get_log(&request("file:///tmp/x", 1), None),
            (LogStatus::Rejected, None)
        );
        assert_eq!(
            decide_get_log(&request("", 1), Some(9)),
            (LogStatus::Rejected, None),
            "rejection wins over the in-flight bookkeeping"
        );
        let mut req = request("https://example.test/up", 1);
        req.log.oldest_timestamp = Some(Utc::now());
        req.log.latest_timestamp = Some(Utc::now() - Duration::hours(1));
        assert_eq!(decide_get_log(&req, None), (LogStatus::Rejected, None));
        req.log.latest_timestamp = Some(Utc::now() + Duration::hours(1));
        assert_eq!(decide_get_log(&req, None).0, LogStatus::Accepted);
    }

    #[test]
    fn security_log_terminal_status_models_failure_injection() {
        assert_eq!(terminal_status(false), UploadLogStatus::Uploaded);
        assert_eq!(terminal_status(true), UploadLogStatus::UploadFailure);
    }

    #[tokio::test]
    async fn security_log_store_tracks_one_upload_and_supersedes() {
        let store = V16jLogUploadStore::new();
        assert_eq!(store.in_flight().await, None);
        assert_eq!(store.begin(1).await, None, "fresh start displaces nothing");
        assert_eq!(store.begin(1).await, Some(1), "a retry displaces itself");
        assert_eq!(store.begin(2).await, Some(1), "a newer request supersedes");
        assert!(!store.is_current(1).await);
        assert!(
            !store.complete(1).await,
            "the superseded upload cannot settle"
        );
        assert_eq!(
            store.in_flight().await,
            Some(2),
            "the newer one stays in flight"
        );
        assert!(store.complete(2).await);
        assert_eq!(store.in_flight().await, None);
    }

    #[tokio::test]
    async fn security_log_store_trigger_report_follows_the_upload() {
        let store = V16jLogUploadStore::new();
        assert_eq!(
            store.trigger_report().await,
            (UploadLogStatus::Idle, None),
            "idle: no requestId"
        );
        store.begin(8).await;
        assert_eq!(
            store.trigger_report().await,
            (UploadLogStatus::Uploading, Some(8)),
            "accepted but nothing reported yet"
        );
        store.record_reported(UploadLogStatus::Uploading, 8).await;
        assert_eq!(
            store.trigger_report().await,
            (UploadLogStatus::Uploading, Some(8))
        );
        store.record_reported(UploadLogStatus::Uploaded, 8).await;
        store.complete(8).await;
        assert_eq!(
            store.trigger_report().await,
            (UploadLogStatus::Idle, None),
            "N01 step 8: back to Idle once the upload ended"
        );
    }
}
