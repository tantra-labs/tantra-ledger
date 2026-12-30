//! GTT / Forever trigger book, two-leg OCO coupling of working orders, and AMO
//! scheduling views (gap 0032 item 2, plan 0008 Phase 1).
//!
//! Pure bookkeeping: the broker calls (placing the triggered child, cancelling
//! or resizing an OCO sibling) are performed by the runtime from the returned
//! [`OcoAction`] / recorded state. No clock is read; timestamps are injected.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tantra_core::{GttOrderSpec, GttStatus, OrderStatus, OrderVariety, Quantity, VenueOrderId};

use super::{
    ClientOrderId, FillOutcome, OrderEntry, OrderError, OrderEvent, OrderStateMachine, ReplaceDelta,
};

/// Upper bound on GTT entries held in the book (active and terminal). Terminal
/// entries are released with [`OrderStateMachine::archive_terminal_gtts`].
pub const MAX_TRACKED_GTTS: usize = 10_000;

/// A tracked GTT / Forever trigger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GttEntry {
    /// Venue GTT id.
    pub id: VenueOrderId,
    /// Current specification (replaced by [`OrderStateMachine::modify_gtt`]).
    pub spec: GttOrderSpec,
    /// Lifecycle status; every non-`Active` status is terminal and immutable.
    pub status: GttStatus,
    /// Index into `spec.legs` of the leg that fired. For an OCO the other leg
    /// is void by construction: it can never fire once the GTT is `Triggered`.
    #[serde(default)]
    pub triggered_leg: Option<usize>,
    /// Child order placed by the trigger.
    #[serde(default)]
    pub child_order: Option<ClientOrderId>,
    /// Registration time.
    pub created_at: DateTime<Utc>,
    /// Last status or spec change.
    pub updated_at: DateTime<Utc>,
}

impl GttEntry {
    /// True once the GTT left `Active`.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.status != GttStatus::Active
    }
}

/// Broker action the runtime must perform after an OCO leg's fill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcoAction {
    /// The leg is fully filled: cancel the sibling (already marked
    /// cancel-requested in the OMS).
    CancelSibling(ClientOrderId),
    /// The leg is partially filled: amend the sibling down so its remaining
    /// quantity equals the leg's remaining (already recorded as a pending
    /// replace in the OMS).
    ResizeSibling {
        /// Sibling to amend.
        sibling: ClientOrderId,
        /// New total (target) quantity for the sibling.
        new_quantity: Quantity,
    },
}

impl OrderEntry {
    /// True for an After-Market Order still waiting for the broker's
    /// acknowledgement at market open (`PendingNew` with `Amo` variety).
    #[must_use]
    pub fn is_amo_scheduled(&self) -> bool {
        self.state == OrderStatus::PendingNew
            && self.spec().is_some_and(|s| s.variety == OrderVariety::Amo)
    }
}

impl OrderStateMachine {
    // ——— GTT book ———

    fn active_gtt_mut(&mut self, id: &VenueOrderId) -> Result<&mut GttEntry, OrderError> {
        let e = self
            .gtts
            .get_mut(&id.0)
            .ok_or_else(|| OrderError::GttNotFound(id.0.clone()))?;
        if e.status != GttStatus::Active {
            return Err(OrderError::GttNotActive {
                id: id.0.clone(),
                status: e.status,
            });
        }
        Ok(e)
    }

    /// Track a new `Active` GTT.
    ///
    /// # Errors
    /// [`OrderError::InvalidGtt`] when the spec fails validation,
    /// [`OrderError::GttDuplicate`] for a known id,
    /// [`OrderError::GttBookFull`] at [`MAX_TRACKED_GTTS`].
    pub fn register_gtt(
        &mut self,
        id: VenueOrderId,
        spec: GttOrderSpec,
        now: DateTime<Utc>,
    ) -> Result<(), OrderError> {
        spec.validate()
            .map_err(|e| OrderError::InvalidGtt(e.to_string()))?;
        if self.gtts.contains_key(&id.0) {
            return Err(OrderError::GttDuplicate(id.0));
        }
        if self.gtts.len() >= MAX_TRACKED_GTTS {
            return Err(OrderError::GttBookFull {
                limit: MAX_TRACKED_GTTS,
            });
        }
        self.gtts.insert(
            id.0.clone(),
            GttEntry {
                id,
                spec,
                status: GttStatus::Active,
                triggered_leg: None,
                child_order: None,
                created_at: now,
                updated_at: now,
            },
        );
        Ok(())
    }

    /// Look up a GTT.
    #[must_use]
    pub fn gtt(&self, id: &VenueOrderId) -> Option<&GttEntry> {
        self.gtts.get(&id.0)
    }

    /// All tracked GTTs in id order.
    pub fn gtts(&self) -> impl Iterator<Item = &GttEntry> {
        self.gtts.values()
    }

    /// Replace an `Active` GTT's specification.
    ///
    /// # Errors
    /// [`OrderError::GttNotFound`], [`OrderError::GttNotActive`],
    /// [`OrderError::InvalidGtt`].
    pub fn modify_gtt(
        &mut self,
        id: &VenueOrderId,
        spec: GttOrderSpec,
        now: DateTime<Utc>,
    ) -> Result<(), OrderError> {
        let e = self.active_gtt_mut(id)?;
        spec.validate()
            .map_err(|e| OrderError::InvalidGtt(e.to_string()))?;
        e.spec = spec;
        e.updated_at = now;
        Ok(())
    }

    /// Leg `leg_index` fired and placed `child`. Moves `Active -> Triggered`.
    /// For an OCO the other leg is void by construction (the GTT is terminal).
    ///
    /// # Errors
    /// [`OrderError::GttNotFound`], [`OrderError::GttNotActive`],
    /// [`OrderError::InvalidGtt`] for an out-of-range leg index.
    pub fn gtt_triggered(
        &mut self,
        id: &VenueOrderId,
        leg_index: usize,
        child: ClientOrderId,
        now: DateTime<Utc>,
    ) -> Result<(), OrderError> {
        let e = self.active_gtt_mut(id)?;
        if leg_index >= e.spec.legs.len() {
            return Err(OrderError::InvalidGtt(format!(
                "leg index {leg_index} out of range"
            )));
        }
        e.status = GttStatus::Triggered;
        e.triggered_leg = Some(leg_index);
        e.child_order = Some(child);
        e.updated_at = now;
        Ok(())
    }

    fn gtt_end(
        &mut self,
        id: &VenueOrderId,
        status: GttStatus,
        now: DateTime<Utc>,
    ) -> Result<(), OrderError> {
        let e = self.active_gtt_mut(id)?;
        e.status = status;
        e.updated_at = now;
        Ok(())
    }

    /// `Active -> Cancelled`.
    ///
    /// # Errors
    /// [`OrderError::GttNotFound`], [`OrderError::GttNotActive`].
    pub fn gtt_cancelled(
        &mut self,
        id: &VenueOrderId,
        now: DateTime<Utc>,
    ) -> Result<(), OrderError> {
        self.gtt_end(id, GttStatus::Cancelled, now)
    }

    /// `Active -> Expired`.
    ///
    /// # Errors
    /// [`OrderError::GttNotFound`], [`OrderError::GttNotActive`].
    pub fn gtt_expired(&mut self, id: &VenueOrderId, now: DateTime<Utc>) -> Result<(), OrderError> {
        self.gtt_end(id, GttStatus::Expired, now)
    }

    /// `Active -> Rejected`.
    ///
    /// # Errors
    /// [`OrderError::GttNotFound`], [`OrderError::GttNotActive`].
    pub fn gtt_rejected(
        &mut self,
        id: &VenueOrderId,
        now: DateTime<Utc>,
    ) -> Result<(), OrderError> {
        self.gtt_end(id, GttStatus::Rejected, now)
    }

    /// Drop terminal GTTs last updated strictly before `before` and return
    /// them for the persistence layer.
    pub fn archive_terminal_gtts(&mut self, before: DateTime<Utc>) -> Vec<GttEntry> {
        let ids: Vec<String> = self
            .gtts
            .iter()
            .filter(|(_, e)| e.is_terminal() && e.updated_at < before)
            .map(|(k, _)| k.clone())
            .collect();
        ids.iter().filter_map(|k| self.gtts.remove(k)).collect()
    }

    // ——— OCO coupling of working orders ———

    /// Couple two working orders one-cancels-other.
    ///
    /// Fill-driven actions are produced by [`OrderStateMachine::apply`] (see
    /// [`OcoAction`]); fills routed through the lower-level mutators directly
    /// do not trigger them.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] for an untracked order,
    /// [`OrderError::OrderNotActive`] for a terminal one,
    /// [`OrderError::InvalidOcoLink`] when the ids are equal, either is already
    /// linked, or the known specs differ in instrument or side.
    pub fn link_oco(&mut self, a: &ClientOrderId, b: &ClientOrderId) -> Result<(), OrderError> {
        if a == b {
            return Err(OrderError::InvalidOcoLink("legs must be distinct".into()));
        }
        let mut specs = Vec::with_capacity(2);
        for id in [a, b] {
            let e = self.orders.get(id).ok_or(OrderError::OrderNotFound(*id))?;
            if e.is_terminal() {
                return Err(OrderError::OrderNotActive {
                    order_id: *id,
                    status: e.state,
                });
            }
            if self.oco_links.contains_key(id) {
                return Err(OrderError::InvalidOcoLink(format!(
                    "{id} is already linked"
                )));
            }
            specs.push(e.spec());
        }
        if let [Some(x), Some(y)] = specs[..]
            && (x.instrument != y.instrument || x.side != y.side)
        {
            return Err(OrderError::InvalidOcoLink(
                "legs must share instrument and side".into(),
            ));
        }
        self.oco_links.insert(*a, *b);
        self.oco_links.insert(*b, *a);
        Ok(())
    }

    /// The OCO sibling of `id`, if linked.
    #[must_use]
    pub fn oco_sibling(&self, id: &ClientOrderId) -> Option<ClientOrderId> {
        self.oco_links.get(id).copied()
    }

    /// Each link once, as `(smaller id, larger id)`.
    pub(super) fn oco_pairs(&self) -> Vec<(ClientOrderId, ClientOrderId)> {
        self.oco_links
            .iter()
            .filter(|(a, b)| a < b)
            .map(|(a, b)| (*a, *b))
            .collect()
    }

    /// Post-`apply` OCO bookkeeping for `id`.
    pub(super) fn oco_after_apply(
        &mut self,
        id: &ClientOrderId,
        event: &OrderEvent,
        fill: Option<&FillOutcome>,
    ) -> Option<OcoAction> {
        let sibling = self.oco_links.get(id).copied()?;
        let leg = self.orders.get(id)?;
        let state = leg.state;
        if leg.is_terminal() {
            self.oco_links.remove(id);
            self.oco_links.remove(&sibling);
            let sib_open = self.orders.get(&sibling).is_some_and(|s| !s.is_terminal());
            if state == OrderStatus::Filled
                && sib_open
                && matches!(fill, Some(FillOutcome::Applied { .. }))
                && self.request_cancel_flag(&sibling)
            {
                return Some(OcoAction::CancelSibling(sibling));
            }
            return None;
        }
        if state == OrderStatus::PartiallyFilled
            && matches!(event, OrderEvent::Fill(_))
            && matches!(fill, Some(FillOutcome::Applied { .. }))
        {
            let leg_remaining = leg.remaining_quantity().value();
            let sib = self.orders.get(&sibling)?;
            if sib.is_terminal() {
                return None;
            }
            let new_total = sib.filled_quantity().value() + leg_remaining;
            if new_total <= sib.filled_quantity().value()
                || new_total >= sib.target_quantity().value()
            {
                return None;
            }
            let q = Quantity::try_new(new_total).ok()?;
            self.request_modify(&sibling, ReplaceDelta::quantity(q))
                .ok()?;
            return Some(OcoAction::ResizeSibling {
                sibling,
                new_quantity: q,
            });
        }
        None
    }

    fn request_cancel_flag(&mut self, id: &ClientOrderId) -> bool {
        self.cancel_requested.insert(*id);
        true
    }

    // ——— AMO ———

    /// After-Market Orders still waiting (`PendingNew`) for the broker to
    /// accept them at market open.
    pub fn amo_scheduled(&self) -> impl Iterator<Item = &OrderEntry> {
        self.orders.values().filter(|e| e.is_amo_scheduled())
    }
}
