//! OCPP 2.0.1 transaction start and stop points for the Charge Point simulator:
//! the live `TxStartPoint` / `TxStopPoint` sets, and the driver hooks for the
//! points that need no state of their own beyond the charging state.
//!
//! The station acts on the sets held in its device model
//! (`TxCtrlr.TxStartPoint` / `TxCtrlr.TxStopPoint`, see
//! [`V201DeviceModel`](crate::v201_device_model::V201DeviceModel)), which
//! [`ChargePointConfig::tx_start_points`](crate::ChargePointConfig::tx_start_points)
//! and `tx_stop_points` seed at construction and a CSMS can change with
//! `SetVariables`. [`ChargePoint::tx_start_points`] and
//! [`ChargePoint::tx_stop_points`] read them back.
//!
//! The hooks, all driven by the application or a test (a pure simulator has no
//! sensors), all 2.0.1-only:
//!
//! | Hook | Start point it can open on | Stop point it can end on |
//! |---|---|---|
//! | [`ev_detected`](ChargePoint::ev_detected) | `ParkingBayOccupancy` | — |
//! | [`ev_departed`](ChargePoint::ev_departed) | — | `ParkingBayOccupancy` |
//! | [`energy_transfer_stopped`](ChargePoint::energy_transfer_stopped) | — | `EnergyTransfer`, `PowerPathClosed` |
//! | [`power_path_opened`](ChargePoint::power_path_opened) | — | `EnergyTransfer`, `PowerPathClosed` |
//!
//! The other points have their hooks in the crate root: `Authorized`
//! ([`start_transaction`](ChargePoint::start_transaction),
//! [`deauthorize`](ChargePoint::deauthorize)), `EVConnected`
//! ([`plug_in_cable`](ChargePoint::plug_in_cable),
//! [`unplug_cable`](ChargePoint::unplug_cable)), `PowerPathClosed` and
//! `EnergyTransfer` starts ([`power_path_closed`](ChargePoint::power_path_closed),
//! [`energy_transfer_started`](ChargePoint::energy_transfer_started)) and
//! [`transition_charging_state`](ChargePoint::transition_charging_state).
//! `DataSigned` has no hook: it cannot be modelled and is refused everywhere a
//! point list is accepted.

use ocpp_types::common::Reason;
use ocpp_types::v201::{
    ChargingStateEnumType, ReasonEnumType, TriggerReasonEnumType, TxStartStopPointEnumType,
};
use ocpp_types::{ConnectorId, OcppError, OcppResult, OcppVersion};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::info;

use crate::v201_transaction::{self, EndReasons};
use crate::{v201_now, ChargePoint, ChargingStateChangeOutcome, TxStopPointOutcome, V201Session};

/// Whether the power path is closed in `state`: the contactor is closed and the
/// EV may draw power — `Charging`, or `SuspendedEV` (closed, the EV draws
/// nothing).
fn power_path_closed_in(state: ChargingStateEnumType) -> bool {
    matches!(
        state,
        ChargingStateEnumType::Charging | ChargingStateEnumType::SuspendedEV
    )
}

/// Whether energy flows in `state`: only `Charging`.
fn energy_transfer_in(state: ChargingStateEnumType) -> bool {
    state == ChargingStateEnumType::Charging
}

/// The `Ended` reasons for a charging-state change `from → to`, when it stops a
/// condition of one of the configured `stop_points`; `None` when it ends nothing.
///
/// - `EnergyTransfer` ends when energy stops flowing: `from` is `Charging` and
///   `to` is not.
/// - `PowerPathClosed` ends when the power path opens: `from` has it closed
///   (`Charging`, `SuspendedEV`) and `to` has it open (`EVConnected`,
///   `SuspendedEVSE`, `Idle`).
///
/// Both are edges: a change between two states that both lack the condition
/// (`EVConnected → SuspendedEVSE`) never held it, so it ends nothing. Either
/// configured point firing ends the transaction, with
/// `triggerReason = ChargingStateChanged` and `stoppedReason = StoppedByEV` when
/// `to` is `SuspendedEV` (the EV stopped drawing), `Local` otherwise.
pub(crate) fn stop_point_end_reasons(
    stop_points: &[TxStartStopPointEnumType],
    from: ChargingStateEnumType,
    to: ChargingStateEnumType,
) -> Option<EndReasons> {
    let energy_stopped = stop_points.contains(&TxStartStopPointEnumType::EnergyTransfer)
        && energy_transfer_in(from)
        && !energy_transfer_in(to);
    let power_path_opened = stop_points.contains(&TxStartStopPointEnumType::PowerPathClosed)
        && power_path_closed_in(from)
        && !power_path_closed_in(to);
    (energy_stopped || power_path_opened).then_some(EndReasons {
        stopped_reason: if to == ChargingStateEnumType::SuspendedEV {
            ReasonEnumType::StoppedByEV
        } else {
            ReasonEnumType::Local
        },
        trigger_reason: TriggerReasonEnumType::ChargingStateChanged,
    })
}

impl ChargePoint {
    /// The `TxStartPoint` set the station acts on now: the device-model variable
    /// `TxCtrlr.TxStartPoint`, seeded from
    /// [`ChargePointConfig::tx_start_points`](crate::ChargePointConfig::tx_start_points)
    /// and changed by a CSMS `SetVariables`.
    ///
    /// Only the 2.0.1 transaction hooks consult it; a 1.6J station reports the
    /// configured value but never acts on it.
    pub async fn tx_start_points(&self) -> Vec<TxStartStopPointEnumType> {
        self.v201_device_model.read().await.tx_start_points()
    }

    /// The `TxStopPoint` set the station acts on now: the device-model variable
    /// `TxCtrlr.TxStopPoint`, seeded from
    /// [`ChargePointConfig::tx_stop_points`](crate::ChargePointConfig::tx_stop_points)
    /// and changed by a CSMS `SetVariables`.
    ///
    /// Only the 2.0.1 transaction hooks consult it; a 1.6J station reports the
    /// configured value but never acts on it.
    pub async fn tx_stop_points(&self) -> Vec<TxStartStopPointEnumType> {
        self.v201_device_model.read().await.tx_stop_points()
    }

    /// Whether the live `TxStartPoint` set includes `point`.
    pub(crate) async fn tx_starts_on(&self, point: TxStartStopPointEnumType) -> bool {
        self.tx_start_points().await.contains(&point)
    }

    /// Whether the live `TxStopPoint` set includes `point`.
    pub(crate) async fn tx_stops_on(&self, point: TxStartStopPointEnumType) -> bool {
        self.tx_stop_points().await.contains(&point)
    }

    /// Model **energy transfer stopping** on a 2.0.1 station: `Charging` moves to
    /// `SuspendedEV` when the EV stops drawing (`suspended_by_ev`) or to
    /// `SuspendedEVSE` when the EVSE stops supplying (a 0 A limit, load
    /// management, the CSMS pausing delivery).
    ///
    /// A convenience over
    /// [`transition_charging_state`](Self::transition_charging_state) that names
    /// the physical event, and the hook for the `EnergyTransfer` and
    /// `PowerPathClosed` [`TxStopPoint`](crate::ChargePointConfig::tx_stop_points)s.
    /// The target is entered from whatever state the session is in (a
    /// `SuspendedEV` session whose EVSE then pauses too moves on to
    /// `SuspendedEVSE`); an already-held target is a redundant no-op.
    ///
    /// # Outcome
    ///
    /// - **No transaction on `evse_id`** (or no such EVSE) →
    ///   [`NoTransaction`](ChargingStateChangeOutcome::NoTransaction), nothing sent.
    /// - **Already in the target state** →
    ///   [`Redundant`](ChargingStateChangeOutcome::Redundant), nothing sent.
    /// - **No stop point holds** → one `TransactionEvent(Updated,
    ///   ChargingStateChanged)` at the next `seqNo`, reported as
    ///   [`Emitted`](ChargingStateChangeOutcome::Emitted).
    /// - **A stop point holds** → the transaction ends instead, through the
    ///   claimed [`stop_transaction`](Self::stop_transaction) close path with the
    ///   connector's latest energy reading: one `TransactionEvent(Ended,
    ///   ChargingStateChanged)` with `stoppedReason = StoppedByEV` when
    ///   `suspended_by_ev` and `Local` otherwise, reported as
    ///   [`Ended`](ChargingStateChangeOutcome::Ended). `EnergyTransfer` holds when
    ///   the session was `Charging`; `PowerPathClosed` when it was `Charging` or
    ///   `SuspendedEV` and the target is `SuspendedEVSE`.
    ///
    /// V201-only: a call on a `V16J` station is refused with
    /// [`OcppError::NotSupported`].
    pub async fn energy_transfer_stopped(
        &self,
        evse_id: i32,
        suspended_by_ev: bool,
    ) -> OcppResult<ChargingStateChangeOutcome> {
        self.require_v201("TxStopPoint(EnergyTransfer)")?;
        let new_state = if suspended_by_ev {
            ChargingStateEnumType::SuspendedEV
        } else {
            ChargingStateEnumType::SuspendedEVSE
        };
        self.emit_transaction_state_change(
            evse_id,
            new_state,
            TriggerReasonEnumType::ChargingStateChanged,
        )
        .await
    }

    /// Model the **power path opening** (the contactor opening) on a 2.0.1
    /// station: the session moves to `EVConnected`, cable still in, no power
    /// path. The hook for the `PowerPathClosed` and `EnergyTransfer`
    /// [`TxStopPoint`](crate::ChargePointConfig::tx_stop_points)s.
    ///
    /// The outcomes are those of
    /// [`energy_transfer_stopped`](Self::energy_transfer_stopped), with
    /// `EVConnected` as the target: a plain `Updated` when no stop point holds,
    /// and under a stop point (the session was `Charging` or `SuspendedEV`) an
    /// `Ended` with `stoppedReason = Local`. It never opens a transaction — the
    /// `EVConnected` start point opens on [`plug_in_cable`](Self::plug_in_cable).
    ///
    /// V201-only: a call on a `V16J` station is refused with
    /// [`OcppError::NotSupported`].
    pub async fn power_path_opened(&self, evse_id: i32) -> OcppResult<ChargingStateChangeOutcome> {
        self.require_v201("TxStopPoint(PowerPathClosed)")?;
        self.emit_transaction_state_change(
            evse_id,
            ChargingStateEnumType::EVConnected,
            TriggerReasonEnumType::ChargingStateChanged,
        )
        .await
    }

    /// Model a **vehicle detected in the parking bay** on a 2.0.1 station — the
    /// `ParkingBayOccupancy` `TxStartPoint`.
    ///
    /// # Outcome
    ///
    /// - **A transaction is already open on `evse_id`** → the vehicle is already
    ///   accounted for: [`Redundant`](ChargingStateChangeOutcome::Redundant),
    ///   nothing sent.
    /// - **No transaction and `ParkingBayOccupancy` is a start point** → the
    ///   detection *opens* the transaction: one `TransactionEvent(Started,
    ///   EVDetected, chargingState = Idle)` at `seqNo 0`, with no `idToken` (the
    ///   driver is not authorized yet) and no meter reading, reported as
    ///   [`Opened`](ChargingStateChangeOutcome::Opened). Like a plug-opened
    ///   transaction it is plug-initiated and unauthorized: a later
    ///   [`plug_in_cable`](Self::plug_in_cable) moves it to `EVConnected`, and
    ///   [`start_transaction`](Self::start_transaction) folds the authorization
    ///   onto it (advancing it to `Charging`) rather than opening a second one.
    /// - **No transaction and the start point is not configured** (or `evse_id`
    ///   names no connector) → inert
    ///   [`NoTransaction`](ChargingStateChangeOutcome::NoTransaction), nothing sent.
    ///
    /// V201-only: a call on a `V16J` station is refused with
    /// [`OcppError::NotSupported`].
    pub async fn ev_detected(&self, evse_id: i32) -> OcppResult<ChargingStateChangeOutcome> {
        self.require_v201("TxStartPoint(ParkingBayOccupancy)")?;

        // Held across the check and the open (see `v201_tx_open_lock`), so two
        // racing starts cannot open two transactions on one EVSE.
        let _opening = self.v201_tx_open_lock.lock().await;
        if self.v201_transaction_on_evse(evse_id).await.is_some() {
            info!(
                evse_id,
                "EV detected on an EVSE that already hosts a transaction; nothing to report"
            );
            return Ok(ChargingStateChangeOutcome::Redundant);
        }
        if !self
            .tx_starts_on(TxStartStopPointEnumType::ParkingBayOccupancy)
            .await
        {
            return Ok(ChargingStateChangeOutcome::NoTransaction);
        }
        self.open_transaction_on_ev_detected(evse_id).await
    }

    /// Open a fresh 2.0.1 transaction *on a bay detection*, for a station whose
    /// `TxStartPoint` includes `ParkingBayOccupancy`: mint a station-chosen
    /// `transactionId`, emit `TransactionEvent(Started, triggerReason = EVDetected,
    /// chargingState = Idle)` at `seqNo 0`, and record the
    /// `active_transactions` mapping and [`V201Session`] (seeded
    /// `Idle`, `next_seq_no = 1`, **not yet authorized**, plug-initiated) the rest
    /// of the lifecycle keys on.
    ///
    /// The twin of `open_transaction_on_cable_plug` and
    /// `open_transaction_on_charging_start`; only called from
    /// [`ev_detected`](Self::ev_detected) once it has established that no
    /// transaction is open on the EVSE. An `evse_id` that maps to no connector is
    /// inert. The `Started` is sent *before* any state is recorded, so a failed
    /// CALL leaves no dangling session.
    async fn open_transaction_on_ev_detected(
        &self,
        evse_id: i32,
    ) -> OcppResult<ChargingStateChangeOutcome> {
        let connector_id = match u32::try_from(evse_id)
            .ok()
            .and_then(|id| ConnectorId::new(id).ok())
        {
            Some(cid) if self.connectors.read().await.contains_key(&cid) => cid,
            _ => return Ok(ChargingStateChangeOutcome::NoTransaction),
        };

        let transaction_id = self.next_v201_transaction_id.fetch_add(1, Ordering::SeqCst);
        let txid_str = transaction_id.to_string();
        let request = v201_transaction::transaction_event_started_on_ev_detected(
            &v201_transaction::SessionRef {
                transaction_id: &txid_str,
                evse_id,
                connector_id: 1,
            },
            &v201_now(),
        );
        // `call()` schema-validates both the request and the `.conf`; a failure
        // propagates and records no session, so the open is all-or-nothing.
        let _ack = self.call(request).await?;

        // Session first, then the mapping, so a concurrent resolver never sees the
        // mapping without its session.
        self.v201_sessions.write().await.insert(
            transaction_id,
            V201Session {
                id_tag: String::new(),
                next_seq_no: Arc::new(AtomicI32::new(1)),
                authorized: Arc::new(AtomicBool::new(false)),
                // Physically initiated: a subsequent authorization folds onto this
                // transaction rather than opening a second.
                plug_initiated: true,
                group_id_token: None,
                charging_state: Arc::new(Mutex::new(ChargingStateEnumType::Idle)),
            },
        );
        self.active_transactions
            .write()
            .await
            .insert(transaction_id, connector_id);

        info!(
            evse_id,
            transaction_id,
            "EV detected on a station with a ParkingBayOccupancy TxStartPoint; \
             opened transaction with TransactionEvent(Started, EVDetected, Idle)"
        );

        Ok(ChargingStateChangeOutcome::Opened {
            transaction_id,
            seq_no: 0,
        })
    }

    /// Model the **vehicle leaving the parking bay** on a 2.0.1 station — the end
    /// of the `ParkingBayOccupancy` condition, which ends the transaction when
    /// `ParkingBayOccupancy` is a configured
    /// [`TxStopPoint`](crate::ChargePointConfig::tx_stop_points). The counterpart
    /// of [`ev_detected`](Self::ev_detected), and like
    /// [`unplug_cable`](Self::unplug_cable) it only ever ends a transaction.
    ///
    /// # Outcome
    ///
    /// - **No transaction open on `evse_id`** (or no such EVSE) →
    ///   [`NoTransaction`](TxStopPointOutcome::NoTransaction), nothing sent.
    /// - **A transaction is open and `ParkingBayOccupancy` is a stop point** → it
    ///   ends through the claimed [`stop_transaction`](Self::stop_transaction)
    ///   path: one `TransactionEvent(Ended)` with `triggerReason = EVDeparted`,
    ///   `stoppedReason = EVDisconnected` and the connector's latest energy
    ///   reading, reported as [`Ended`](TxStopPointOutcome::Ended).
    /// - **A transaction is open but it is not a stop point** →
    ///   [`NotAStopPoint`](TxStopPointOutcome::NotAStopPoint): the transaction
    ///   continues and nothing is sent.
    ///
    /// V201-only: a call on a `V16J` station is refused with
    /// [`OcppError::NotSupported`].
    pub async fn ev_departed(&self, evse_id: i32) -> OcppResult<TxStopPointOutcome> {
        self.require_v201("TxStopPoint(ParkingBayOccupancy)")?;

        let Some(transaction_id) = self.v201_transaction_on_evse(evse_id).await else {
            return Ok(TxStopPointOutcome::NoTransaction);
        };
        if !self
            .tx_stops_on(TxStartStopPointEnumType::ParkingBayOccupancy)
            .await
        {
            info!(
                evse_id,
                transaction_id,
                "EV left the bay, but ParkingBayOccupancy is not a TxStopPoint; transaction continues"
            );
            return Ok(TxStopPointOutcome::NotAStopPoint);
        }

        self.end_transaction_at_stop_point(transaction_id, Reason::EVDisconnected, None)
            .await?;
        Ok(TxStopPointOutcome::Ended { transaction_id })
    }

    /// Refuse a 2.0.1-only hook on a 1.6J station.
    fn require_v201(&self, what: &str) -> OcppResult<()> {
        if self.config.protocol_version == OcppVersion::V201 {
            Ok(())
        } else {
            Err(OcppError::NotSupported {
                feature: format!(
                    "{what} is an OCPP 2.0.1 transaction rule; not available on a 1.6J station"
                ),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChargingStateEnumType as State;
    use TxStartStopPointEnumType as Point;

    const ALL_STATES: [State; 5] = [
        State::Charging,
        State::SuspendedEV,
        State::SuspendedEVSE,
        State::EVConnected,
        State::Idle,
    ];

    fn ends(stop_points: &[Point], from: State, to: State) -> Option<ReasonEnumType> {
        stop_point_end_reasons(stop_points, from, to).map(|reasons| {
            assert_eq!(
                reasons.trigger_reason,
                TriggerReasonEnumType::ChargingStateChanged
            );
            reasons.stopped_reason
        })
    }

    #[test]
    fn no_stop_point_ends_nothing() {
        for from in ALL_STATES {
            for to in ALL_STATES {
                assert_eq!(ends(&[], from, to), None, "{from:?} -> {to:?}");
                assert_eq!(
                    ends(&[Point::EVConnected, Point::Authorized], from, to),
                    None,
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn energy_transfer_ends_when_the_state_leaves_charging() {
        let stop = [Point::EnergyTransfer];
        assert_eq!(
            ends(&stop, State::Charging, State::SuspendedEV),
            Some(ReasonEnumType::StoppedByEV)
        );
        for to in [State::SuspendedEVSE, State::EVConnected, State::Idle] {
            assert_eq!(
                ends(&stop, State::Charging, to),
                Some(ReasonEnumType::Local),
                "Charging -> {to:?}"
            );
        }
        // Moves that do not leave `Charging` end nothing.
        assert_eq!(ends(&stop, State::Charging, State::Charging), None);
        for from in [State::SuspendedEV, State::SuspendedEVSE, State::EVConnected] {
            for to in ALL_STATES {
                assert_eq!(ends(&stop, from, to), None, "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn power_path_closed_ends_when_the_power_path_opens() {
        let stop = [Point::PowerPathClosed];
        // Closed (Charging, SuspendedEV) -> open (SuspendedEVSE, EVConnected, Idle).
        for from in [State::Charging, State::SuspendedEV] {
            for to in [State::SuspendedEVSE, State::EVConnected, State::Idle] {
                assert_eq!(
                    ends(&stop, from, to),
                    Some(ReasonEnumType::Local),
                    "{from:?} -> {to:?}"
                );
            }
        }
        // Closed -> closed, and open -> anything, end nothing: in particular the
        // EV pausing draw keeps the path closed, and a session that never had the
        // path closed is not ended by moving between open states.
        assert_eq!(ends(&stop, State::Charging, State::SuspendedEV), None);
        assert_eq!(ends(&stop, State::SuspendedEV, State::Charging), None);
        for from in [State::SuspendedEVSE, State::EVConnected, State::Idle] {
            for to in ALL_STATES {
                assert_eq!(ends(&stop, from, to), None, "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn stopped_by_ev_names_the_new_state_not_the_old_one() {
        // With both points configured, the EV pausing draw (-> SuspendedEV) still
        // stops energy transfer and says so; every other target is `Local`.
        let both = [Point::EnergyTransfer, Point::PowerPathClosed];
        assert_eq!(
            ends(&both, State::Charging, State::SuspendedEV),
            Some(ReasonEnumType::StoppedByEV)
        );
        assert_eq!(
            ends(&both, State::Charging, State::SuspendedEVSE),
            Some(ReasonEnumType::Local)
        );
        // SuspendedEV -> SuspendedEVSE opens the power path (energy was already
        // off), so only PowerPathClosed ends it.
        assert_eq!(
            ends(&both, State::SuspendedEV, State::SuspendedEVSE),
            Some(ReasonEnumType::Local)
        );
        assert_eq!(
            ends(
                &[Point::EnergyTransfer],
                State::SuspendedEV,
                State::SuspendedEVSE
            ),
            None
        );
    }
}
