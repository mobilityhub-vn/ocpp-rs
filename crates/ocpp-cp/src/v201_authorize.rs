//! OCPP 2.0.1 `Authorize` for the Charge Point simulator.
//!
//! [`ChargePoint::authorize`] takes a 1.6J-style `idTag` string and answers with
//! a 1.6J [`IdTagInfo`]; on a 2.0.1 station it does that over the 2.0.1
//! `Authorize` message (`idToken` in, `idTokenInfo` out). This module holds the
//! 2.0.1 half: [`ChargePoint::authorize_v201`], which returns the CSMS's full
//! 2.0.1 answer, and the pure mapping from `IdTokenInfoType` onto `IdTagInfo`
//! that lets `authorize` keep its signature on both versions.

use chrono::{DateTime, Utc};
use ocpp_messages::v201::{AuthorizeRequest, AuthorizeResponse};
use ocpp_types::common::IdTagInfo;
use ocpp_types::v201::{IdTokenEnumType, IdTokenInfoType, IdTokenType};
use ocpp_types::{OcppError, OcppResult, OcppVersion};
use tracing::info;

use crate::local_list::v201_status_to_v16j;
use crate::ChargePoint;

/// Answer a 2.0.1 `idTokenInfo` in the 1.6J [`IdTagInfo`] shape.
///
/// - `status`: `Accepted`, `Blocked`, `Expired`, `Invalid` and `ConcurrentTx`
///   carry over; `NoCredit`, `NotAllowedTypeEVSE`, `NotAtThisLocation`,
///   `NotAtThisTime` and `Unknown` have no 1.6J twin and become `Invalid`.
/// - `groupIdToken` becomes `parentIdTag` (the group the token belongs to).
/// - `cacheExpiryDateTime` becomes `expiryDate`; a value that is not an RFC 3339
///   timestamp is dropped (the entry then lives for the cache's own TTL).
///
/// The rest of `idTokenInfo` (charging priority, languages, `evseId`, personal
/// message) has no 1.6J field and is not carried.
pub(crate) fn id_token_info_to_id_tag_info(info: &IdTokenInfoType) -> IdTagInfo {
    IdTagInfo {
        status: v201_status_to_v16j(info.status),
        parent_id_tag: info
            .group_id_token
            .as_ref()
            .map(|group| group.id_token.clone()),
        expiry_date: info
            .cache_expiry_date_time
            .as_deref()
            .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
            .map(|stamp| stamp.with_timezone(&Utc)),
    }
}

impl ChargePoint {
    /// Authorize `id_token` with the CSMS over the OCPP 2.0.1 `Authorize`
    /// message and return the CSMS's full answer — the `idTokenInfo` with its
    /// 2.0.1-only statuses (`NoCredit`, `NotAtThisLocation`, ...), charging
    /// priority, languages, `evseId` restriction, `groupIdToken` and personal
    /// message.
    ///
    /// Use it to present a token of any [`IdTokenType`] kind (`Central`, `eMAID`,
    /// `KeyCode`, ...). [`authorize`](Self::authorize) is the 1.6J-shaped
    /// counterpart that works on both versions; on a 2.0.1 station it presents
    /// its tag as an `ISO14443` token and reports the answer as an
    /// [`IdTagInfo`].
    ///
    /// This always asks the CSMS: the Local Authorization List and the
    /// authorization cache hold a 1.6J-shaped summary, which cannot stand in for
    /// the full 2.0.1 answer. The answer *does* refresh the authorization cache
    /// (keyed by the token's `idToken` string, mapped as
    /// [`authorize`](Self::authorize) maps it), so a later
    /// [`authorize`](Self::authorize) of the same token can be served from it.
    /// There is no offline fallback either: an unreachable CSMS is the
    /// [`OcppError`] the transport reports (`Timeout`, ...).
    ///
    /// The CSMS's decision is a protocol outcome, not an error: a `Blocked` or
    /// `NoCredit` token is returned as `Ok`, and acting on its status is the
    /// caller's job.
    ///
    /// V201-only: a call on a `V16J` station is refused with
    /// [`OcppError::NotSupported`]; use [`authorize`](Self::authorize) there.
    pub async fn authorize_v201(&self, id_token: IdTokenType) -> OcppResult<AuthorizeResponse> {
        if self.config.protocol_version != OcppVersion::V201 {
            return Err(OcppError::NotSupported {
                feature:
                    "the 2.0.1 Authorize (idToken) is an OCPP 2.0.1 message; not available on a 1.6J station"
                        .to_string(),
            });
        }

        let id = id_token.id_token.clone();
        // The authorization cache is keyed by the bare tag `authorize` presents
        // as an ISO 14443 card, so only that kind of token is cached: an eMAID
        // or central token with the same text is a different identity.
        let cacheable = id_token.kind == IdTokenEnumType::Iso14443;
        let response = self
            .call(AuthorizeRequest {
                id_token,
                certificate: None,
                iso15118_certificate_hash_data: None,
                custom_data: None,
            })
            .await?;

        let id_tag_info = id_token_info_to_id_tag_info(&response.id_token_info);
        info!(
            status = ?response.id_token_info.status,
            mapped = ?id_tag_info.status,
            "2.0.1 Authorize answered; cached as the 1.6J-shaped result"
        );
        if cacheable {
            self.auth_cache.insert(&id, id_tag_info);
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocpp_types::common::AuthorizationStatus;
    use ocpp_types::v201::{AuthorizationStatusEnumType, IdTokenEnumType};

    fn info(status: AuthorizationStatusEnumType) -> IdTokenInfoType {
        IdTokenInfoType {
            status,
            cache_expiry_date_time: None,
            charging_priority: None,
            language1: None,
            evse_id: None,
            language2: None,
            group_id_token: None,
            personal_message: None,
            custom_data: None,
        }
    }

    #[test]
    fn the_five_shared_statuses_carry_over_and_the_rest_are_invalid() {
        use AuthorizationStatusEnumType as V201;
        for (v201, v16) in [
            (V201::Accepted, AuthorizationStatus::Accepted),
            (V201::Blocked, AuthorizationStatus::Blocked),
            (V201::Expired, AuthorizationStatus::Expired),
            (V201::Invalid, AuthorizationStatus::Invalid),
            (V201::ConcurrentTx, AuthorizationStatus::ConcurrentTx),
            (V201::NoCredit, AuthorizationStatus::Invalid),
            (V201::NotAllowedTypeEvse, AuthorizationStatus::Invalid),
            (V201::NotAtThisLocation, AuthorizationStatus::Invalid),
            (V201::NotAtThisTime, AuthorizationStatus::Invalid),
            (V201::Unknown, AuthorizationStatus::Invalid),
        ] {
            assert_eq!(
                id_token_info_to_id_tag_info(&info(v201)).status,
                v16,
                "{v201:?}"
            );
        }
    }

    #[test]
    fn group_token_and_cache_expiry_map_to_parent_tag_and_expiry_date() {
        let mut full = info(AuthorizationStatusEnumType::Accepted);
        full.group_id_token = Some(IdTokenType {
            id_token: "FLEET-1".to_string(),
            kind: IdTokenEnumType::Central,
            additional_info: None,
            custom_data: None,
        });
        full.cache_expiry_date_time = Some("2031-05-01T10:00:00+02:00".to_string());
        let mapped = id_token_info_to_id_tag_info(&full);
        assert_eq!(mapped.parent_id_tag.as_deref(), Some("FLEET-1"));
        assert_eq!(
            mapped.expiry_date,
            Some("2031-05-01T08:00:00Z".parse::<DateTime<Utc>>().unwrap())
        );
    }

    #[test]
    fn an_unparsable_cache_expiry_is_dropped() {
        let mut odd = info(AuthorizationStatusEnumType::Accepted);
        odd.cache_expiry_date_time = Some("next tuesday".to_string());
        assert_eq!(id_token_info_to_id_tag_info(&odd).expiry_date, None);
    }
}
