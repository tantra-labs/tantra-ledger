//! # व्यापार・閻 tantra-ledger-oms
//!
//! Synchronous, deterministic order-management state machine for Indian
//! equities. The engine never places an order directly: it validates, prices,
//! and forwards order requests to brokers (ADR 0032 §7). Here the OMS owns the
//! SEBI order lifecycle: idempotency by client order ID, strict legal state
//! transitions, and fill reconciliation against the confirmed target quantity.
//!
//! # Migration notes (Tier 1B, `honba-kokoro-oms` → `tantra-ledger-oms`)
//!
//! - Every duplicated type (`Exchange`, `InstrumentId`, `OrderSide::{Long,Short}`,
//!   `OrderType` flags, `TimeInForce::{GTC,IOC,FOK,GTT,GFD}`, `Currency`, `Money`,
//!   `Quantity(u64)`, `Price`, `OrderStatus::{Pending,Received,Partial}`) was
//!   deleted; the canonical [`tantra_core`] vocabulary is used exclusively.
//! - Submission and cancellation are pure synchronous state transitions, not
//!   `async` functions. Time is injected: every entry point takes an explicit
//!   `now: DateTime<Utc>`, and IDs are never minted with `Uuid::new_v4()`
//!   inside the domain (the caller-supplied request carries the correlation ID).
//! - The canonical [`OrderStatus`] vocabulary has no `PendingCancel` state, so a
//!   cancellation *request* is tracked as a side flag on the state machine
//!   ([`OrderStateMachine::request_cancel`]) rather than as an order state. The
//!   order stays in its live state (fills keep applying) until the broker
//!   confirms ([`OrderStateMachine::cancel_acked`]) or refuses
//!   ([`OrderStateMachine::cancel_rejected`]) the cancel.
//! - A fill reported after `Cancelled` / `Expired` (cancel-vs-fill race) is
//!   accounted for and returned as [`FillOutcome::LateFill`]; the terminal state
//!   is kept.
//! - The obsolete OMS-local `CostBasisLot` was deleted; tax-lot accounting is
//!   owned by `tantra-ledger-portfolio` (`TaxLot` / `AccountState::match_lots`).

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use tantra_core::{GttStatus, Money, OrderAck, OrderRequest, Quantity};
use thiserror::Error;
use uuid::Uuid;

mod bracket;
mod gtt;
mod spec;
mod trade_manager;

pub use bracket::{BracketEvent, BracketId, BracketOrder, BracketView};
pub use gtt::{GttEntry, MAX_TRACKED_GTTS, OcoAction};
pub use spec::{OrderSpec, ReplaceDelta};
pub use trade_manager::{
    ActiveTarget, ActiveTargetKind, TradeAction, TradeManager, TradeManagerEvent, TradeSnapshot,
};

// ——————————————————————————————————————————————————————————————————————————
// Canonical vocabulary (re-exported so downstream gates import only this crate)
// ——————————————————————————————————————————————————————————————————————————

pub use tantra_core::{
    ClientOrderId, Currency, Exchange, FillReport, InstrumentId, OrderSide, OrderStatus, OrderType,
    Price, TimeInForce,
};

/// Hard per-order quantity ceiling (pre-trade sanity limit, portfolio-agnostic).
pub const MAX_QUANTITY_PER_ORDER: u64 = 1_000_000;

/// Bound on distinct fills (exec ids) tracked per order for replay dedupe.
pub const MAX_FILLS_PER_ORDER: usize = 4096;

// ———————————————————————————————————————————————————————————————————
// Errors
// ———————————————————————————————————————————————————————————————————

/// Comprehensive order-layer error enumeration.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OrderError {
    /// Order already tracks [`MAX_FILLS_PER_ORDER`] distinct fills.
    #[error("order {order_id} exceeds the per-order fill limit of {limit}")]
    TooManyFills {
        /// Offending order.
        order_id: ClientOrderId,
        /// Configured limit.
        limit: usize,
    },
    /// Fill accounting failed (fee currency mismatch, overflow, VWAP failure).
    #[error("fill accounting failed for order {order_id}")]
    FillAccounting {
        /// Offending order.
        order_id: ClientOrderId,
    },
    /// Request quantity exceeds [`MAX_QUANTITY_PER_ORDER`].
    #[error("quantity {0} exceeds the per-order limit of {MAX_QUANTITY_PER_ORDER}")]
    QuantityExceedsLimit(Quantity),
    /// The daily realized loss breached the configured maximum.
    #[error("daily loss limit exceeded: today_pnl {today_pnl} < -{max_loss}")]
    DailyLossLimitExceeded {
        /// Realized PnL accumulated today.
        today_pnl: Decimal,
        /// Configured absolute daily loss ceiling.
        max_loss: Decimal,
    },
    /// Validation rejected the request (zero quantity, negative commission, ...).
    #[error("invalid parameters")]
    InvalidParameters,
    /// The referenced client order ID is unknown to the state machine.
    #[error("order not found: {0}")]
    OrderNotFound(ClientOrderId),
    /// The referenced order is in a terminal state and cannot receive fills or cancellations.
    #[error("order {order_id} is not active (status {status:?})")]
    OrderNotActive {
        /// The client order ID that was addressed.
        order_id: ClientOrderId,
        /// The terminal state it reached.
        status: OrderStatus,
    },
    /// Request notional (reference price × quantity) exceeds the configured
    /// per-order notional ceiling (`OmsConfig::max_notional_per_order`).
    #[error("notional {notional} exceeds the configured per-order limit of {max}")]
    NotionalExceedsLimit {
        /// The notional computed from the market reference price.
        notional: Decimal,
        /// The configured ceiling.
        max: Decimal,
    },
    /// The worst-case band-edge fill price deviates from the market reference
    /// beyond the configured price collar (`OmsConfig::price_collar_bps`).
    #[error(
        "price {requested} deviates from reference {reference} beyond the {collar_bps} bps collar"
    )]
    PriceCollarViolation {
        /// The band-edge price (ask for a buy, bid for a sell).
        requested: Decimal,
        /// The market reference price (last trade).
        reference: Decimal,
        /// The configured collar half-width in basis points.
        collar_bps: u32,
    },
    /// A fill would push cumulative filled quantity beyond the confirmed target.
    #[error("fill for {order_id} would exceed target {target} (projected {filled})")]
    FillExceedsTarget {
        /// The client order ID the fill belongs to.
        order_id: ClientOrderId,
        /// Confirmed target quantity.
        target: Quantity,
        /// The quantity that would have been cumulative after this fill.
        filled: Quantity,
    },
    /// The client order ID is already registered (idempotency violation).
    #[error("duplicate client order ID: {0}")]
    DuplicateClientOrderId(String),
    /// Broker / venue plumbing failure surfaced through the OMS.
    #[error("broker error: {0}")]
    BrokerError(String),
    /// A bracket-order aggregate failed construction or a lifecycle invariant
    /// (gap 0012): stop on the wrong side of the entry, non-positive target
    /// quantity, duplicate/re-mismatched entry fill, or an operation on a
    /// closed bracket.
    #[error("invalid bracket: {0}")]
    InvalidBracket(String),
    /// A trailing-stop update would widen the protective stop (mirrors
    /// `tantra-risk` gap 0005): a long stop may only tighten upward
    /// (`new >= current`), a short stop may only tighten downward
    /// (`new <= current`).
    #[error("stop widening refused: {new} would widen the current stop {current}")]
    StopWidening {
        /// The resting stop before the update.
        current: Price,
        /// The requested stop that would widen the protective level.
        new: Price,
    },
    /// A stop-quantity update exceeds the remaining open quantity (or is
    /// negative) — a resting stop over-selling the closed partial quantity
    /// would flip the net position short.
    #[error("stop quantity must be non-negative and at most the open quantity")]
    StopQtyExceedsOpen,
    /// A partial exit would push the remaining open quantity below zero
    /// (short-flip guard).
    #[error("quantity mismatch: partial exit exceeds the open quantity")]
    QuantityMismatch,
    /// The referenced GTT is not tracked.
    #[error("gtt not found: {0}")]
    GttNotFound(String),
    /// The GTT id is already tracked.
    #[error("duplicate gtt id: {0}")]
    GttDuplicate(String),
    /// The GTT already left `Active`; terminal GTTs are immutable.
    #[error("gtt {id} is not active (status {status:?})")]
    GttNotActive {
        /// GTT id.
        id: String,
        /// Its terminal status.
        status: GttStatus,
    },
    /// The GTT book holds [`MAX_TRACKED_GTTS`] entries.
    #[error("gtt book is full (limit {limit})")]
    GttBookFull {
        /// Configured limit.
        limit: usize,
    },
    /// The GTT spec or a leg index is invalid.
    #[error("invalid gtt: {0}")]
    InvalidGtt(String),
    /// An OCO link between two working orders was refused.
    #[error("invalid oco link: {0}")]
    InvalidOcoLink(String),
}

/// Attempted an illegal order-state transition.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransitionError {
    /// The transition `(from -> to)` is not part of the legal SEBI lifecycle graph.
    #[error("illegal transition {from:?} -> {to:?}")]
    Illegal {
        /// Source state.
        from: OrderStatus,
        /// Target state.
        to: OrderStatus,
    },
    /// The client order ID is already registered.
    #[error("duplicate client order ID: {client_order_id}")]
    DuplicateClientOrderId {
        /// The offending client order ID.
        client_order_id: String,
    },
    /// The entry violates an [`OrderEntry`] invariant (e.g. state inconsistent
    /// with the filled quantity).
    #[error("invalid order entry: {reason}")]
    InvalidEntry {
        /// Description of the violated invariant.
        reason: String,
    },
}

// ———————————————————————————————————————————————————————————————————
// OMS context types (canvas the risk gate and broker adapters fill in)
// ———————————————————————————————————————————————————————————————————

/// Market data snapshot used for price-collar validation around submission.
#[derive(Debug, Clone)]
pub struct MarketData {
    /// Instrument the quotes belong to.
    pub instrument: InstrumentId,
    /// Best bid.
    pub bid: Price,
    /// Best ask.
    pub ask: Price,
    /// Last traded price.
    pub last: Price,
    /// Volume accumulated for the day so far.
    pub volume: Quantity,
    /// Quote timestamp, supplied by the caller (never minted here).
    pub timestamp: DateTime<Utc>,
}

/// OMS configuration knobs.
#[derive(Debug, Clone)]
pub struct OmsConfig {
    /// Maximum notional value per single order, if configured.
    pub max_notional_per_order: Option<Decimal>,
    /// Maximum quantity per single order, if configured (falls back to
    /// [`MAX_QUANTITY_PER_ORDER`]).
    pub max_quantity_per_order: Option<Quantity>,
    /// Maximum absolute daily realized loss, if configured.
    pub max_daily_loss: Option<Money>,
    /// Price-collar half-width in basis points, if configured.
    pub price_collar_bps: Option<u32>,
    /// Time in force applied when a request omits one.
    pub default_time_in_force: TimeInForce,
}

/// Point-in-time snapshot of OMS-wide counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OmsSnapshot {
    /// Orders registered so far.
    pub total_orders: u64,
    /// Orders that reached `Filled`.
    pub total_filled: u64,
    /// Orders that reached `Cancelled`.
    pub total_cancelled: u64,
    /// Commission charged so far.
    pub total_commission: Money,
    /// Statutory/other fees charged so far.
    pub total_fees: Money,
    /// Open bracket-order aggregates (gap 0012), for the UI and chat tool
    /// surface. Empty when the OMS tracks no open brackets.
    #[serde(default)]
    pub open_brackets: Vec<BracketView>,
}

impl Default for OmsSnapshot {
    fn default() -> Self {
        Self {
            total_orders: 0,
            total_filled: 0,
            total_cancelled: 0,
            total_commission: Money::inr(Decimal::ZERO),
            total_fees: Money::inr(Decimal::ZERO),
            open_brackets: Vec::new(),
        }
    }
}

/// Portfolio state consumed by pre-submission risk checks.
#[derive(Debug, Clone)]
pub struct PortfolioRiskState {
    /// Free cash available for new orders.
    pub cash: Money,
    /// Net quantity held per instrument.
    pub positions: BTreeMap<InstrumentId, Quantity>,
    /// Realized PnL accumulated today.
    pub today_pnl: Money,
    /// Absolute daily loss limit.
    pub max_daily_loss: Money,
    /// Price-collar half-width in basis points, if configured.
    pub price_collar_bps: Option<u32>,
}

// ———————————————————————————————————————————————————————————————————
// Order lifecycle aggregate
// ———————————————————————————————————————————————————————————————————

/// One tracked order inside [`OrderStateMachine`].
///
/// The entry carries *both* identifier spellings of the same order: the
/// canonical string key ([`ClientOrderId`]) and the correlation UUID embedded
/// in the wire request, so acknowledgements can be built without re-parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "OrderEntryParts")]
pub struct OrderEntry {
    client_order_id: ClientOrderId,
    client_order_uuid: Uuid,
    order_id: String,
    state: OrderStatus,
    target_quantity: Quantity,
    filled_quantity: Quantity,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    avg_fill_price: Option<Price>,
    total_fees: Money,
    total_commission: Money,
    exec_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spec: Option<OrderSpec>,
}

/// Result of [`OrderStateMachine::process_fill`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillOutcome {
    /// The fill was new and has been applied.
    Applied {
        /// State after applying the fill.
        state: OrderStatus,
        /// True when the cumulative fill reached the target.
        fully_filled: bool,
    },
    /// The fill id was already applied; nothing changed.
    Duplicate {
        /// Current state of the order.
        state: OrderStatus,
    },
    /// The fill arrived after the order became `Cancelled` or `Expired`
    /// (cancel-vs-fill race). It was accounted for (quantity, VWAP, fees) but
    /// the terminal state is unchanged.
    LateFill {
        /// Terminal state of the order (unchanged).
        state: OrderStatus,
        /// Cumulative filled quantity after applying the fill.
        filled_quantity: Quantity,
    },
}

/// Lifecycle event applied to an order through [`OrderStateMachine::apply`].
///
/// A replace (quantity amend) is a side request like a cancel: state is
/// unchanged and fills stay accepted until the broker acks or rejects it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OrderEvent {
    /// Broker acknowledged the order (`PendingNew -> New`; idempotent).
    Ack,
    /// Broker rejected the order.
    Reject,
    /// Execution report; deduped by fill id, may be a late fill after cancel.
    Fill(Box<FillReport>),
    /// Cancel was sent to the broker; state is unchanged, fills stay accepted.
    CancelRequested,
    /// Broker confirmed the cancel (`-> Cancelled`).
    CancelAcked,
    /// Broker refused the cancel; the order stays live.
    CancelRejected,
    /// The order expired at the venue.
    Expire,
    /// A quantity amend was sent to the broker; state is unchanged and fills
    /// stay accepted. Replaces any earlier pending replace.
    ///
    /// Carries the full [`ReplaceDelta`]; legacy payloads with only
    /// `new_quantity` still parse.
    ReplaceRequested(ReplaceDelta),
    /// Broker confirmed the pending replace; the whole delta applies atomically.
    ReplaceAcked,
    /// Broker refused the pending replace; the order is unchanged.
    ReplaceRejected,
}

/// One durable record of the OMS event log (gap 0019, slice A).
///
/// Replaying the records in order through [`OrderStateMachine::from_events`]
/// reconstructs the exact order book. Timestamps are caller-injected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OrderLogRecord {
    /// An order was registered.
    Registered {
        /// Canonical client order id.
        client_order_id: ClientOrderId,
        /// Correlation UUID of the originating request.
        client_order_uuid: Uuid,
        /// Platform order id.
        order_id: String,
        /// State at registration.
        initial_state: OrderStatus,
        /// Target quantity.
        target_quantity: Quantity,
        /// Registration time.
        at: DateTime<Utc>,
        /// Order specification (absent in legacy logs).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spec: Option<OrderSpec>,
    },
    /// A lifecycle event was applied.
    Applied {
        /// Target order.
        client_order_id: ClientOrderId,
        /// The applied event.
        event: OrderEvent,
        /// Application time.
        at: DateTime<Utc>,
    },
    /// Two working orders were coupled one-cancels-other (replay calls
    /// [`OrderStateMachine::link_oco`]; `at` is audit-only). The sibling
    /// cancel / resize that a later fill causes is derived by replaying the
    /// `Applied` records, so it is not logged separately.
    OcoLinked {
        /// First leg.
        a: ClientOrderId,
        /// Second leg.
        b: ClientOrderId,
        /// Link time.
        at: DateTime<Utc>,
    },
}

/// Current [`OrderBookSnapshot`] schema version.
pub const OMS_SNAPSHOT_SCHEMA_VERSION: u32 = 3;

/// Oldest [`OrderBookSnapshot`] schema version [`OrderStateMachine::restore`] accepts.
pub const OMS_SNAPSHOT_MIN_SCHEMA_VERSION: u32 = 1;

/// Serializable point-in-time image of the order book (distinct from the
/// metrics-only [`OmsSnapshot`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderBookSnapshot {
    /// Schema version, see [`OMS_SNAPSHOT_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// Tracked orders in client-order-id key order.
    pub orders: Vec<OrderEntry>,
    /// Orders with a pending cancel request.
    pub cancel_requested: Vec<ClientOrderId>,
    /// Legacy (v1) pending quantity replaces; v2 writes this empty and uses
    /// [`OrderBookSnapshot::pending_modify`].
    #[serde(default)]
    pub pending_replace: Vec<(ClientOrderId, Quantity)>,
    /// Orders with a pending full replace and its delta.
    #[serde(default)]
    pub pending_modify: Vec<(ClientOrderId, ReplaceDelta)>,
    /// Attached bracket aggregates.
    #[serde(default)]
    pub brackets: Vec<BracketOrder>,
    /// GTT / Forever triggers (v3).
    #[serde(default)]
    pub gtts: Vec<GttEntry>,
    /// OCO-coupled working-order pairs (v3), each once as `(smaller, larger)`.
    #[serde(default)]
    pub oco_links: Vec<(ClientOrderId, ClientOrderId)>,
}

/// Errors from snapshot restore and event-log replay.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OrderLogError {
    /// Snapshot written by an unsupported schema version.
    #[error("unsupported OMS snapshot schema version {found} (supported: {supported})")]
    UnsupportedSchemaVersion {
        /// Version found in the snapshot.
        found: u32,
        /// Version this build understands.
        supported: u32,
    },
    /// Snapshot content violates an order-book invariant.
    #[error("invalid OMS snapshot: {0}")]
    Invalid(String),
    /// A log record failed to replay.
    #[error("replay failed at record {index}: {cause}")]
    Replay {
        /// Zero-based index of the failing record.
        index: usize,
        /// Rendered underlying error.
        cause: String,
    },
}

/// Result of [`OrderStateMachine::apply`]: the state edge taken.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    /// State before the event.
    pub from: OrderStatus,
    /// State after the event (equal to `from` for no-op events).
    pub to: OrderStatus,
    /// Fill accounting outcome; `Some` only for [`OrderEvent::Fill`].
    pub fill: Option<FillOutcome>,
    /// Error from routing an entry fill into an attached bracket. The order's
    /// own fill accounting is already committed when this is `Some`.
    pub bracket_error: Option<OrderError>,
    /// Broker action required by an OCO-coupled sibling after this event.
    pub oco_action: Option<OcoAction>,
}

/// Raw field set used to rebuild an [`OrderEntry`] from persisted state via
/// [`OrderEntry::restore`] (gap 0016(a)). Field meanings match [`OrderEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OrderEntryParts {
    /// See [`OrderEntry::client_order_id`].
    pub client_order_id: ClientOrderId,
    /// See [`OrderEntry::client_order_uuid`].
    pub client_order_uuid: Uuid,
    /// See [`OrderEntry::order_id`].
    pub order_id: String,
    /// See [`OrderEntry::state`].
    pub state: OrderStatus,
    /// See [`OrderEntry::target_quantity`].
    pub target_quantity: Quantity,
    /// See [`OrderEntry::filled_quantity`].
    pub filled_quantity: Quantity,
    /// See [`OrderEntry::created_at`].
    pub created_at: DateTime<Utc>,
    /// See [`OrderEntry::updated_at`].
    pub updated_at: DateTime<Utc>,
    /// See [`OrderEntry::avg_fill_price`].
    pub avg_fill_price: Option<Price>,
    /// See [`OrderEntry::total_fees`].
    pub total_fees: Money,
    /// See [`OrderEntry::total_commission`].
    pub total_commission: Money,
    /// See [`OrderEntry::exec_ids`].
    pub exec_ids: BTreeSet<String>,
    /// See [`OrderEntry::spec`]; absent in legacy payloads.
    #[serde(default)]
    pub spec: Option<OrderSpec>,
}

impl TryFrom<OrderEntryParts> for OrderEntry {
    type Error = OrderLogError;

    fn try_from(parts: OrderEntryParts) -> Result<Self, Self::Error> {
        Self::restore(parts)
    }
}

impl OrderEntry {
    /// Rebuild an entry from persisted fields, validating its invariants.
    ///
    /// Checks: positive target; `filled <= target`; state/quantity
    /// consistency (`PendingNew`/`New` unfilled, `PartiallyFilled` strictly
    /// between 0 and target, `Filled` equal to target); average price present
    /// iff anything filled; `updated_at >= created_at`; non-negative fees and
    /// commission; `exec_ids` within [`MAX_FILLS_PER_ORDER`].
    ///
    /// # Errors
    /// [`OrderLogError::Invalid`] naming the violated invariant.
    pub fn restore(parts: OrderEntryParts) -> Result<Self, OrderLogError> {
        let entry = Self {
            client_order_id: parts.client_order_id,
            client_order_uuid: parts.client_order_uuid,
            order_id: parts.order_id,
            state: parts.state,
            target_quantity: parts.target_quantity,
            filled_quantity: parts.filled_quantity,
            created_at: parts.created_at,
            updated_at: parts.updated_at,
            avg_fill_price: parts.avg_fill_price,
            total_fees: parts.total_fees,
            total_commission: parts.total_commission,
            exec_ids: parts.exec_ids,
            spec: parts.spec,
        };
        entry.validate()?;
        Ok(entry)
    }

    /// Check the invariants documented on [`OrderEntry::restore`].
    fn validate(&self) -> Result<(), OrderLogError> {
        let id = self.client_order_id;
        let bad = |why: &str| Err(OrderLogError::Invalid(format!("order {id}: {why}")));
        let (target, filled) = (self.target_quantity.value(), self.filled_quantity.value());
        if target <= Decimal::ZERO {
            return bad("target quantity must be positive");
        }
        if filled > target {
            return bad("filled quantity exceeds target");
        }
        let state_ok = match self.state {
            OrderStatus::PendingNew | OrderStatus::New => filled.is_zero(),
            OrderStatus::PartiallyFilled => filled > Decimal::ZERO && filled < target,
            OrderStatus::Filled => filled == target,
            OrderStatus::Cancelled | OrderStatus::Rejected | OrderStatus::Expired => true,
        };
        if !state_ok {
            return bad("state inconsistent with filled quantity");
        }
        if self.avg_fill_price.is_some() != (filled > Decimal::ZERO) {
            return bad("average fill price must be present iff quantity is filled");
        }
        if self.updated_at < self.created_at {
            return bad("updated_at precedes created_at");
        }
        if self.total_fees.amount() < Decimal::ZERO
            || self.total_commission.amount() < Decimal::ZERO
        {
            return bad("fees and commission must be non-negative");
        }
        if self.exec_ids.len() > MAX_FILLS_PER_ORDER {
            return bad("too many exec ids");
        }
        Ok(())
    }

    /// Record a mutation time; a caller clock that steps backwards never moves
    /// `updated_at` back, so a live entry always satisfies [`Self::validate`].
    fn touch(&mut self, now: DateTime<Utc>) {
        self.updated_at = self.updated_at.max(now);
    }

    /// Canonical client order identifier (state-machine key).
    #[must_use]
    pub fn client_order_id(&self) -> ClientOrderId {
        self.client_order_id
    }

    /// Correlation UUID carried by the originating [`OrderRequest`].
    #[must_use]
    pub fn client_order_uuid(&self) -> Uuid {
        self.client_order_uuid
    }

    /// Platform-assigned order identifier (deterministic, derived from the request).
    #[must_use]
    pub fn order_id(&self) -> &str {
        &self.order_id
    }

    /// Current lifecycle state.
    #[must_use]
    pub fn state(&self) -> OrderStatus {
        self.state
    }

    /// Confirmed target quantity from the submitted request.
    #[must_use]
    pub fn target_quantity(&self) -> Quantity {
        self.target_quantity
    }

    /// Cumulative filled quantity (never exceeds [`OrderEntry::target_quantity`]).
    #[must_use]
    pub fn filled_quantity(&self) -> Quantity {
        self.filled_quantity
    }

    /// Creation timestamp injected by the caller.
    #[must_use]
    pub fn created_at(&self) -> DateTime<Utc> {
        self.created_at
    }

    /// Last transition timestamp injected by the caller.
    #[must_use]
    pub fn updated_at(&self) -> DateTime<Utc> {
        self.updated_at
    }

    /// Decimal volume-weighted average fill price (`None` until the first
    /// fill); non-terminating quotients round at `rust_decimal`'s 28-digit
    /// precision.
    #[must_use]
    pub fn avg_fill_price(&self) -> Option<Price> {
        self.avg_fill_price
    }

    /// Cumulative total cost (fees incl. brokerage) of applied fills.
    #[must_use]
    pub fn total_fees(&self) -> Money {
        self.total_fees
    }

    /// Cumulative broker commission of applied fills.
    #[must_use]
    pub fn total_commission(&self) -> Money {
        self.total_commission
    }

    /// Fill ids (broker exec ids) already applied; bounded by
    /// [`MAX_FILLS_PER_ORDER`]. An order that reaches the bound rejects further
    /// fills with [`OrderError::TooManyFills`] and needs operator reconciliation.
    #[must_use]
    pub fn exec_ids(&self) -> &BTreeSet<String> {
        &self.exec_ids
    }

    /// Convenience for constructing a fresh (unfilled) entry.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client_order_id: ClientOrderId,
        client_order_uuid: Uuid,
        order_id: impl Into<String>,
        initial_state: OrderStatus,
        target_quantity: Quantity,
        created_at: DateTime<Utc>,
    ) -> Self {
        Self {
            client_order_id,
            client_order_uuid,
            order_id: order_id.into(),
            state: initial_state,
            target_quantity,
            filled_quantity: Quantity::ZERO,
            created_at,
            updated_at: created_at,
            avg_fill_price: None,
            total_fees: Money::zero_inr(),
            total_commission: Money::zero_inr(),
            exec_ids: BTreeSet::new(),
            spec: None,
        }
    }

    /// Attach the order specification.
    #[must_use]
    pub fn with_spec(mut self, spec: OrderSpec) -> Self {
        self.spec = Some(spec);
        self
    }

    /// The order specification (`None` only for legacy restored entries).
    #[must_use]
    pub fn spec(&self) -> Option<&OrderSpec> {
        self.spec.as_ref()
    }

    /// Validate `delta` against the entry's current state and return the
    /// resulting target quantity and (when the spec is known) spec.
    fn validated_spec(
        &self,
        delta: &ReplaceDelta,
    ) -> Result<(Quantity, Option<OrderSpec>), OrderError> {
        let target = delta.new_quantity.unwrap_or(self.target_quantity);
        if target.value() <= self.filled_quantity.value() {
            return Err(OrderError::InvalidParameters);
        }
        if let Some(d) = delta.new_disclosed_qty
            && (d.value() <= Decimal::ZERO || d.value() > target.value())
        {
            return Err(OrderError::InvalidParameters);
        }
        let spec = self
            .spec
            .as_ref()
            .map(|s| s.with_delta(delta))
            .transpose()?;
        Ok((target, spec))
    }

    /// Quantity still pending execution.
    #[must_use]
    pub fn remaining_quantity(&self) -> Quantity {
        Quantity::try_new(
            (self.target_quantity.value() - self.filled_quantity.value()).max(Decimal::ZERO),
        )
        .expect("non-negative quantity")
    }

    /// True once the cumulative fill reaches the target quantity.
    #[must_use]
    pub fn is_fully_filled(&self) -> bool {
        self.state == OrderStatus::Filled
    }

    /// True if no further fills or cancellations are applicable.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }
}

/// Order state machine managing the SEBI order lifecycle with idempotency and
/// fill reconciliation.
///
/// - Keys are canonical [`ClientOrderId`]s (idempotency guaranteed per order).
/// - [`OrderStateMachine::process_fill`] transitions to `PartiallyFilled` while
///   cumulative fills remain below the target and to `Filled` once the target
///   is reached; fills beyond the target are strictly rejected and replayed
///   fills (same `fill_id`) are idempotent `Duplicate`s, so the cumulative
///   counter can never be double-counted (gap 0017).
/// - Terminal states are absorbing: no transition out is legal. The only
///   post-terminal accounting is a [`FillOutcome::LateFill`] on a `Cancelled`
///   / `Expired` order.
/// - A pending cancellation is a side flag (`cancel_requested`), not an order
///   state: see [`OrderStateMachine::request_cancel`].
#[derive(Debug, Clone)]
pub struct OrderStateMachine {
    orders: BTreeMap<ClientOrderId, OrderEntry>,
    /// Orders with a cancel request awaiting broker confirmation.
    cancel_requested: BTreeSet<ClientOrderId>,
    pending_replace: BTreeMap<ClientOrderId, ReplaceDelta>,
    /// Attached bracket aggregates keyed by id.
    brackets: BTreeMap<BracketId, BracketOrder>,
    /// GTT book keyed by venue id.
    gtts: BTreeMap<String, GttEntry>,
    /// Bidirectional OCO links between working orders.
    oco_links: BTreeMap<ClientOrderId, ClientOrderId>,
    /// Incrementally maintained aggregates behind [`OrderStateMachine::snapshot`].
    counters: Counters,
    /// Ids evicted by [`OrderStateMachine::archive_terminal`], oldest first.
    archived_order: VecDeque<ClientOrderId>,
    /// Set view of `archived_order` for O(log n) duplicate checks.
    archived_ids: BTreeSet<ClientOrderId>,
    /// Maximum number of archived ids retained for idempotency.
    idempotency_window: usize,
}

/// Default number of archived client order ids kept for duplicate rejection.
pub const DEFAULT_IDEMPOTENCY_WINDOW: usize = 100_000;

/// Aggregates over the live order book, updated in the mutators.
#[derive(Debug, Clone)]
struct Counters {
    total_filled: u64,
    total_cancelled: u64,
    /// INR amounts (every accepted fill is INR; see `process_fill`).
    total_commission: Decimal,
    total_fees: Decimal,
}

impl Counters {
    const fn zero() -> Self {
        Self {
            total_filled: 0,
            total_cancelled: 0,
            total_commission: Decimal::ZERO,
            total_fees: Decimal::ZERO,
        }
    }

    fn from_orders(orders: &BTreeMap<ClientOrderId, OrderEntry>) -> Self {
        let mut c = Self::zero();
        for o in orders.values() {
            match o.state {
                OrderStatus::Filled => c.total_filled += 1,
                OrderStatus::Cancelled => c.total_cancelled += 1,
                _ => {}
            }
            c.total_commission += o.total_commission.amount();
            c.total_fees += o.total_fees.amount();
        }
        c
    }
}

impl Default for OrderStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl OrderStateMachine {
    /// Capture the order book (orders in key order) for persistence.
    #[must_use]
    pub fn to_snapshot(&self) -> OrderBookSnapshot {
        OrderBookSnapshot {
            schema_version: OMS_SNAPSHOT_SCHEMA_VERSION,
            orders: self.orders.values().cloned().collect(),
            cancel_requested: self.cancel_requested.iter().copied().collect(),
            pending_replace: Vec::new(),
            pending_modify: self
                .pending_replace
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            brackets: self.brackets.values().cloned().collect(),
            gtts: self.gtts.values().cloned().collect(),
            oco_links: self.oco_pairs(),
        }
    }

    /// Rebuild a machine from a snapshot, validating its invariants.
    ///
    /// # Errors
    /// [`OrderLogError::UnsupportedSchemaVersion`] on a version mismatch;
    /// [`OrderLogError::Invalid`] for duplicate ids, overfilled entries, or a
    /// cancel request on an unknown or terminal order.
    pub fn restore(snapshot: OrderBookSnapshot) -> Result<Self, OrderLogError> {
        if !(OMS_SNAPSHOT_MIN_SCHEMA_VERSION..=OMS_SNAPSHOT_SCHEMA_VERSION)
            .contains(&snapshot.schema_version)
        {
            return Err(OrderLogError::UnsupportedSchemaVersion {
                found: snapshot.schema_version,
                supported: OMS_SNAPSHOT_SCHEMA_VERSION,
            });
        }
        let mut orders = BTreeMap::new();
        for entry in snapshot.orders {
            entry.validate()?;
            let id = entry.client_order_id;
            if orders.insert(id, entry).is_some() {
                return Err(OrderLogError::Invalid(format!("duplicate order id {id}")));
            }
        }
        let mut cancel_requested = BTreeSet::new();
        for id in snapshot.cancel_requested {
            match orders.get(&id) {
                None => {
                    return Err(OrderLogError::Invalid(format!(
                        "cancel requested for unknown order {id}"
                    )));
                }
                Some(e) if e.is_terminal() => {
                    return Err(OrderLogError::Invalid(format!(
                        "cancel requested for terminal order {id}"
                    )));
                }
                Some(_) => {
                    cancel_requested.insert(id);
                }
            }
        }
        let mut pending_replace = BTreeMap::new();
        let legacy = snapshot
            .pending_replace
            .into_iter()
            .map(|(id, qty)| (id, ReplaceDelta::quantity(qty)));
        for (id, delta) in legacy.chain(snapshot.pending_modify) {
            if orders.get(&id).is_some_and(|e| !e.is_terminal()) {
                pending_replace.insert(id, delta);
            }
        }
        let mut brackets = BTreeMap::new();
        for bracket in snapshot.brackets {
            let id = bracket.bracket_id.clone();
            if brackets.insert(id.clone(), bracket).is_some() {
                return Err(OrderLogError::Invalid(format!("duplicate bracket id {id}")));
            }
        }
        let mut gtts = BTreeMap::new();
        for g in snapshot.gtts {
            g.spec
                .validate()
                .map_err(|e| OrderLogError::Invalid(format!("gtt {}: {e}", g.id.0)))?;
            let key = g.id.0.clone();
            if gtts.insert(key.clone(), g).is_some() {
                return Err(OrderLogError::Invalid(format!("duplicate gtt id {key}")));
            }
        }
        let mut oco_links = BTreeMap::new();
        for (a, b) in snapshot.oco_links {
            let open = |id: &ClientOrderId| orders.get(id).is_some_and(|e| !e.is_terminal());
            if a == b || oco_links.contains_key(&a) || oco_links.contains_key(&b) {
                return Err(OrderLogError::Invalid(format!("invalid oco link {a}/{b}")));
            }
            if open(&a) && open(&b) {
                oco_links.insert(a, b);
                oco_links.insert(b, a);
            }
        }
        let counters = Counters::from_orders(&orders);
        Ok(Self {
            orders,
            cancel_requested,
            pending_replace,
            brackets,
            gtts,
            oco_links,
            counters,
            archived_order: VecDeque::new(),
            archived_ids: BTreeSet::new(),
            idempotency_window: DEFAULT_IDEMPOTENCY_WINDOW,
        })
    }

    /// Replay an ordered event log into a fresh machine.
    ///
    /// # Errors
    /// [`OrderLogError::Replay`] naming the failing record index.
    pub fn from_events(
        records: impl IntoIterator<Item = OrderLogRecord>,
    ) -> Result<Self, OrderLogError> {
        let mut oms = Self::new();
        for (index, record) in records.into_iter().enumerate() {
            oms.replay_record(&record)
                .map_err(|cause| OrderLogError::Replay { index, cause })?;
        }
        Ok(oms)
    }

    /// Apply a single log record to this machine.
    ///
    /// # Errors
    /// [`OrderLogError::Replay`] (index `0`) wrapping the underlying error.
    pub fn replay_into(&mut self, record: &OrderLogRecord) -> Result<(), OrderLogError> {
        self.replay_record(record)
            .map_err(|cause| OrderLogError::Replay { index: 0, cause })
    }

    fn replay_record(&mut self, record: &OrderLogRecord) -> Result<(), String> {
        match record {
            OrderLogRecord::Registered {
                client_order_id,
                client_order_uuid,
                order_id,
                initial_state,
                target_quantity,
                at,
                spec,
            } => {
                let mut entry = OrderEntry::new(
                    *client_order_id,
                    *client_order_uuid,
                    order_id.clone(),
                    *initial_state,
                    *target_quantity,
                    *at,
                );
                entry.spec.clone_from(spec);
                self.register_order(entry).map_err(|e| e.to_string())
            }
            OrderLogRecord::Applied {
                client_order_id,
                event,
                at,
            } => self
                .apply(client_order_id, event, *at)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            OrderLogRecord::OcoLinked { a, b, .. } => {
                self.link_oco(a, b).map_err(|e| e.to_string())
            }
        }
    }
}

impl OrderStateMachine {
    /// Apply a lifecycle `event` to `client_order_id`, dispatching to the
    /// dedicated mutators (all of which drive `transition()`).
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] for an unknown id,
    /// [`OrderError::InvalidParameters`] when a `Fill` names a different order
    /// than `client_order_id`, plus whatever the dispatched mutator returns.
    pub fn apply(
        &mut self,
        client_order_id: &ClientOrderId,
        event: &OrderEvent,
        now: DateTime<Utc>,
    ) -> Result<Transition, OrderError> {
        let from = self
            .get_state(client_order_id)
            .ok_or(OrderError::OrderNotFound(*client_order_id))?;
        let mut fill = None;
        let mut bracket_error = None;
        match event {
            OrderEvent::Ack => {
                self.acknowledge_order(client_order_id, now)?;
            }
            OrderEvent::Reject => {
                self.reject_order(client_order_id, now)?;
            }
            OrderEvent::Fill(report) => {
                if report.client_order_id != *client_order_id {
                    return Err(OrderError::InvalidParameters);
                }
                let outcome = self.process_fill(report.as_ref(), now)?;
                if !matches!(outcome, FillOutcome::Duplicate { .. }) {
                    bracket_error = self.route_entry_fill(report.as_ref(), now).err();
                }
                fill = Some(outcome);
            }
            OrderEvent::CancelRequested => self.request_cancel(client_order_id, now)?,
            OrderEvent::CancelAcked => {
                self.cancel_acked(client_order_id, now)?;
            }
            OrderEvent::CancelRejected => self.cancel_rejected(client_order_id)?,
            OrderEvent::ReplaceRequested(delta) => {
                self.request_modify(client_order_id, delta.clone())?;
            }
            OrderEvent::ReplaceAcked => self.replace_acked(client_order_id, now)?,
            OrderEvent::ReplaceRejected => self.replace_rejected(client_order_id)?,
            OrderEvent::Expire => {
                self.expire_order(client_order_id, now)?;
            }
        }
        let to = self.get_state(client_order_id).unwrap_or(from);
        let oco_action = self.oco_after_apply(client_order_id, event, fill.as_ref());
        Ok(Transition {
            from,
            to,
            fill,
            bracket_error,
            oco_action,
        })
    }

    /// Create a new order state machine.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            orders: BTreeMap::new(),
            cancel_requested: BTreeSet::new(),
            pending_replace: BTreeMap::new(),
            brackets: BTreeMap::new(),
            gtts: BTreeMap::new(),
            oco_links: BTreeMap::new(),
            counters: Counters::zero(),
            archived_order: VecDeque::new(),
            archived_ids: BTreeSet::new(),
            idempotency_window: DEFAULT_IDEMPOTENCY_WINDOW,
        }
    }

    /// Set the archived-id idempotency window (see [`OrderStateMachine::archive_terminal`]).
    /// Shrinking below the current retention forgets the oldest ids.
    #[must_use]
    pub fn with_idempotency_window(mut self, capacity: usize) -> Self {
        self.idempotency_window = capacity;
        self.trim_window();
        self
    }

    fn trim_window(&mut self) {
        while self.archived_order.len() > self.idempotency_window {
            if let Some(old) = self.archived_order.pop_front() {
                self.archived_ids.remove(&old);
            }
        }
    }

    /// Archive terminal orders and return them for the persistence layer.
    ///
    /// # Rollover contract
    /// - **What is archived**: every order in a terminal state (`Filled`,
    ///   `Cancelled`, `Rejected`, `Expired`) whose `updated_at` (its last
    ///   transition or late-fill time) is strictly before `before`. Active
    ///   orders are never touched. Entries are returned in client-order-id
    ///   order; the caller must persist them (event log / archive store)
    ///   before dropping them (gap 0019).
    /// - **What is retained**: the evicted ids go into a bounded FIFO window
    ///   (default [`DEFAULT_IDEMPOTENCY_WINDOW`], see
    ///   [`OrderStateMachine::with_idempotency_window`]); re-registering one is
    ///   still rejected as a duplicate. When the window overflows the oldest
    ///   ids are forgotten and may be registered again.
    /// - **Counters**: [`OrderStateMachine::snapshot`] reflects the live book,
    ///   so archived orders leave `total_*`. Aggregates must be taken from the
    ///   persisted archive.
    /// - **Not persisted**: the window is not part of [`OrderBookSnapshot`]
    ///   (no schema bump); after `restore` it is empty and must be rebuilt by
    ///   the caller if needed. Late fills / events for an archived id yield
    ///   [`OrderError::OrderNotFound`].
    pub fn archive_terminal(&mut self, before: DateTime<Utc>) -> Vec<OrderEntry> {
        let ids: Vec<ClientOrderId> = self
            .orders
            .iter()
            .filter(|(_, e)| e.is_terminal() && e.updated_at < before)
            .map(|(id, _)| *id)
            .collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(entry) = self.orders.remove(&id) {
                self.cancel_requested.remove(&id);
                self.pending_replace.remove(&id);
                if let Some(sib) = self.oco_links.remove(&id) {
                    self.oco_links.remove(&sib);
                }
                if self.archived_ids.insert(id) {
                    self.archived_order.push_back(id);
                }
                out.push(entry);
            }
        }
        self.trim_window();
        self.counters = Counters::from_orders(&self.orders);
        out
    }

    /// Verification hook: recompute the snapshot from the order map (O(n)).
    /// Must always equal [`OrderStateMachine::snapshot`].
    #[must_use]
    pub fn recompute_snapshot(&self) -> OmsSnapshot {
        let c = Counters::from_orders(&self.orders);
        OmsSnapshot {
            total_orders: self.orders.len() as u64,
            total_filled: c.total_filled,
            total_cancelled: c.total_cancelled,
            total_commission: Money::inr(c.total_commission),
            total_fees: Money::inr(c.total_fees),
            open_brackets: self.open_bracket_views(),
        }
    }

    /// Validate the transition `from -> to` against the legal lifecycle graph.
    ///
    /// Returns `Ok(to)` if legal, `Err(TransitionError::Illegal { from, to })`
    /// otherwise. Terminal states are absorbing (`Filled|Cancelled|Rejected|Expired
    /// -> itself` is legal and idempotent; anything else out of them is illegal).
    ///
    /// The `Result` must be handled: ignoring a rejection would silently
    /// corrupt the lifecycle.
    pub fn transition(from: OrderStatus, to: OrderStatus) -> Result<OrderStatus, TransitionError> {
        use OrderStatus::*;
        let ok = matches!(
            (from, to),
            (PendingNew, New)
                | (PendingNew, Rejected)
                | (PendingNew, Cancelled)
                // A first fill may land before the acknowledgement is processed.
                | (PendingNew, PartiallyFilled)
                | (PendingNew, Filled)
                | (PendingNew, Expired)
                | (New, Expired)
                | (PartiallyFilled, Expired)
                | (New, PartiallyFilled)
                | (New, Filled)
                | (New, Cancelled)
                | (New, Rejected)
                // Successive partial fills keep the order partially filled.
                | (PartiallyFilled, PartiallyFilled)
                | (PartiallyFilled, Filled)
                | (PartiallyFilled, Cancelled)
                // Terminal states are absorbing.
                | (Filled, Filled)
                | (Cancelled, Cancelled)
                | (Rejected, Rejected)
                | (Expired, Expired)
        );
        if ok {
            Ok(to)
        } else {
            Err(TransitionError::Illegal { from, to })
        }
    }

    /// Check idempotency: if the client order ID already exists, return error.
    /// If new, return `Ok`.
    ///
    /// # Errors
    /// [`TransitionError::DuplicateClientOrderId`] when the ID is registered.
    pub fn check_idempotency(
        &self,
        client_order_id: &ClientOrderId,
    ) -> Result<(), TransitionError> {
        if self.orders.contains_key(client_order_id) || self.archived_ids.contains(client_order_id)
        {
            Err(TransitionError::DuplicateClientOrderId {
                client_order_id: client_order_id.to_string(),
            })
        } else {
            Ok(())
        }
    }

    /// Register a fully-formed order entry.
    ///
    /// # Errors
    /// [`TransitionError::DuplicateClientOrderId`] when the key already exists;
    /// [`TransitionError::InvalidEntry`] when the entry violates its invariants.
    pub fn register_order(&mut self, entry: OrderEntry) -> Result<(), TransitionError> {
        self.check_idempotency(&entry.client_order_id)?;
        entry
            .validate()
            .map_err(|e| TransitionError::InvalidEntry {
                reason: e.to_string(),
            })?;
        self.orders.insert(entry.client_order_id, entry);
        Ok(())
    }

    /// Register a new order with a validated state, target quantity, and
    /// correlation identifiers.
    ///
    /// Thin convenience over [`OrderStateMachine::register_order`] for call
    /// sites that hold the request identifiers directly.
    ///
    /// # Errors
    /// [`TransitionError::DuplicateClientOrderId`] when the key already exists.
    #[allow(clippy::too_many_arguments)]
    pub fn register_request_ids(
        &mut self,
        client_order_id: ClientOrderId,
        client_order_uuid: Uuid,
        order_id: impl Into<String>,
        initial_state: OrderStatus,
        target_quantity: Quantity,
        created_at: DateTime<Utc>,
    ) -> Result<(), TransitionError> {
        let entry = OrderEntry::new(
            client_order_id,
            client_order_uuid,
            order_id,
            initial_state,
            target_quantity,
            created_at,
        );
        self.register_order(entry)
    }

    /// Validate and register an order request, returning its acknowledgement.
    ///
    /// Pure synchronous state transition: no I/O, no clock, no UUID minting.
    /// The order ID is derived deterministically from the request correlation
    /// UUID; time comes from the `now` parameter.
    ///
    /// # Errors
    /// [`OrderError`]: quantity/validation rejection or duplicate registration.
    pub fn submit_order(
        &mut self,
        request: &OrderRequest,
        now: DateTime<Utc>,
    ) -> Result<OrderAck, OrderError> {
        validate_order_request(request)?;
        let client_order_uuid = request.client_order_id.as_uuid();
        let client_order_id = ClientOrderId::from_uuid(client_order_uuid);
        let order_id = platform_order_id(client_order_uuid);
        let entry = OrderEntry::new(
            client_order_id,
            client_order_uuid,
            order_id,
            OrderStatus::PendingNew,
            request.quantity,
            now,
        )
        .with_spec(OrderSpec::from(request));
        self.register_order(entry).map_err(|e| match e {
            TransitionError::DuplicateClientOrderId { client_order_id } => {
                OrderError::DuplicateClientOrderId(client_order_id)
            }
            TransitionError::InvalidEntry { .. } => OrderError::InvalidParameters,
            other => OrderError::BrokerError(other.to_string()),
        })?;
        Ok(build_order_ack(request, now))
    }

    /// Submit an order request validated against the OMS context canvas
    /// (gap 0011): `OmsConfig`-driven `max_notional_per_order` /
    /// `max_quantity_per_order` / `price_collar_bps` checks against
    /// `MarketData`, and the configured daily-loss ceiling against
    /// `PortfolioRiskState`, before the normal `submit_order` registration.
    ///
    /// # Errors
    /// [`OrderError::NotionalExceedsLimit`],
    /// [`OrderError::PriceCollarViolation`],
    /// [`OrderError::QuantityExceedsLimit`],
    /// [`OrderError::DailyLossLimitExceeded`], plus every `submit_order` error.
    pub fn submit_order_with_context(
        &mut self,
        request: &OrderRequest,
        now: DateTime<Utc>,
        config: &OmsConfig,
        market: Option<&MarketData>,
        risk: Option<&PortfolioRiskState>,
    ) -> Result<OrderAck, OrderError> {
        validate_order_against_context(request, config, market, risk)?;
        self.submit_order(request, now)
    }

    /// Point-in-time snapshot of the OMS counters, maintained from the live
    /// order book (gap 0011): `total_orders` / `total_filled` /
    /// `total_cancelled` are derived from the tracked entries. Commission,
    /// fees are summed from the per-order fill accounting (gap 0017); an entry
    /// whose amount cannot be added (currency mismatch) is skipped. Realized
    /// PnL is not tracked here: see `crate::portfolio`.
    #[must_use]
    pub fn snapshot(&self) -> OmsSnapshot {
        OmsSnapshot {
            total_orders: self.orders.len() as u64,
            total_filled: self.counters.total_filled,
            total_cancelled: self.counters.total_cancelled,
            total_commission: Money::inr(self.counters.total_commission),
            total_fees: Money::inr(self.counters.total_fees),
            open_brackets: self.open_bracket_views(),
        }
    }

    /// Cancel an active order. Terminal states are absorbing, so cancelling a
    /// `Filled` / `Rejected` / `Expired` order is invalid.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown,
    /// [`OrderError::OrderNotActive`] when already terminal.
    pub fn cancel_order(
        &mut self,
        client_order_id: &ClientOrderId,
        now: DateTime<Utc>,
    ) -> Result<OrderAck, OrderError> {
        self.cancel_acked(client_order_id, now)
    }

    /// Broker confirmed the cancellation: move the order to `Cancelled` and
    /// clear any pending cancel request.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown,
    /// [`OrderError::OrderNotActive`] when already terminal.
    pub fn cancel_acked(
        &mut self,
        client_order_id: &ClientOrderId,
        now: DateTime<Utc>,
    ) -> Result<OrderAck, OrderError> {
        let ack = self.terminate(client_order_id, OrderStatus::Cancelled, now)?;
        self.cancel_requested.remove(client_order_id);
        self.pending_replace.remove(client_order_id);
        Ok(ack)
    }

    /// Record that a cancel was sent to the broker. The order state does not
    /// change and fills keep applying until the cancel is acknowledged or
    /// rejected. Idempotent.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown,
    /// [`OrderError::OrderNotActive`] when already terminal.
    pub fn request_cancel(
        &mut self,
        client_order_id: &ClientOrderId,
        _now: DateTime<Utc>,
    ) -> Result<(), OrderError> {
        let entry = self
            .orders
            .get(client_order_id)
            .ok_or(OrderError::OrderNotFound(*client_order_id))?;
        if entry.is_terminal() {
            return Err(OrderError::OrderNotActive {
                order_id: *client_order_id,
                status: entry.state,
            });
        }
        self.cancel_requested.insert(*client_order_id);
        Ok(())
    }

    /// Whether a cancel request is awaiting broker confirmation.
    #[must_use]
    pub fn is_cancel_requested(&self, client_order_id: &ClientOrderId) -> bool {
        self.cancel_requested.contains(client_order_id)
    }

    /// Broker refused the cancellation: clear the pending request; the order
    /// state is unchanged.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown.
    pub fn cancel_rejected(&mut self, client_order_id: &ClientOrderId) -> Result<(), OrderError> {
        if !self.orders.contains_key(client_order_id) {
            return Err(OrderError::OrderNotFound(*client_order_id));
        }
        self.cancel_requested.remove(client_order_id);
        Ok(())
    }

    /// Record that a quantity amend was sent to the broker. Compatibility
    /// wrapper over [`OrderStateMachine::request_modify`].
    ///
    /// # Errors
    /// See [`OrderStateMachine::request_modify`].
    pub fn request_replace(
        &mut self,
        client_order_id: &ClientOrderId,
        new_quantity: Quantity,
    ) -> Result<(), OrderError> {
        self.request_modify(client_order_id, ReplaceDelta::quantity(new_quantity))
    }

    /// Record that a full amend (quantity, price, trigger, type, disclosed
    /// quantity, tif) was sent to the broker. The order state does not change
    /// and fills keep applying. Replaces any earlier pending replace.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown,
    /// [`OrderError::OrderNotActive`] when terminal,
    /// [`OrderError::InvalidParameters`] for an empty delta, a new quantity
    /// not above the filled quantity, a disclosed quantity that is zero or
    /// above the effective quantity, or a price / trigger that does not fit
    /// the effective order type (when the entry's spec is known).
    pub fn request_modify(
        &mut self,
        client_order_id: &ClientOrderId,
        delta: ReplaceDelta,
    ) -> Result<(), OrderError> {
        let entry = self
            .orders
            .get(client_order_id)
            .ok_or(OrderError::OrderNotFound(*client_order_id))?;
        if entry.is_terminal() {
            return Err(OrderError::OrderNotActive {
                order_id: *client_order_id,
                status: entry.state,
            });
        }
        if delta.is_empty() {
            return Err(OrderError::InvalidParameters);
        }
        entry.validated_spec(&delta)?;
        self.pending_replace.insert(*client_order_id, delta);
        Ok(())
    }

    /// Broker confirmed the pending replace: the whole delta (target quantity
    /// and spec fields) applies atomically.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown,
    /// [`OrderError::InvalidParameters`] without a pending replace, or when
    /// late fills now invalidate the delta (the pending replace is cleared and
    /// nothing is applied).
    pub fn replace_acked(
        &mut self,
        client_order_id: &ClientOrderId,
        now: DateTime<Utc>,
    ) -> Result<(), OrderError> {
        if !self.orders.contains_key(client_order_id) {
            return Err(OrderError::OrderNotFound(*client_order_id));
        }
        let delta = self
            .pending_replace
            .remove(client_order_id)
            .ok_or(OrderError::InvalidParameters)?;
        let entry = self
            .orders
            .get_mut(client_order_id)
            .ok_or(OrderError::OrderNotFound(*client_order_id))?;
        let (target, spec) = entry.validated_spec(&delta)?;
        entry.target_quantity = target;
        if spec.is_some() {
            entry.spec = spec;
        }
        entry.touch(now);
        Ok(())
    }

    /// Broker refused the replace: clear the pending request; the order is
    /// unchanged.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown.
    pub fn replace_rejected(&mut self, client_order_id: &ClientOrderId) -> Result<(), OrderError> {
        if !self.orders.contains_key(client_order_id) {
            return Err(OrderError::OrderNotFound(*client_order_id));
        }
        self.pending_replace.remove(client_order_id);
        Ok(())
    }

    /// Whether a replace request is awaiting broker confirmation.
    #[must_use]
    pub fn is_replace_pending(&self, client_order_id: &ClientOrderId) -> bool {
        self.pending_replace.contains_key(client_order_id)
    }

    /// The requested new quantity of a pending replace, if any.
    #[must_use]
    pub fn pending_replace_quantity(&self, client_order_id: &ClientOrderId) -> Option<Quantity> {
        self.pending_replace
            .get(client_order_id)
            .and_then(|d| d.new_quantity)
    }

    /// The full pending replace delta, if any.
    #[must_use]
    pub fn pending_modify(&self, client_order_id: &ClientOrderId) -> Option<&ReplaceDelta> {
        self.pending_replace.get(client_order_id)
    }

    /// Attach a bracket aggregate to a tracked, still-unfilled entry order.
    /// Entry fills for that order are then routed into the bracket by
    /// [`OrderStateMachine::apply`].
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when the bracket's entry order is not
    /// tracked; [`OrderError::InvalidBracket`] for a duplicate bracket id, a
    /// second bracket on the same entry, or an entry that already has fills the
    /// bracket has not seen.
    pub fn attach_bracket(&mut self, bracket: BracketOrder) -> Result<(), OrderError> {
        let cid = bracket.entry.client_order_id;
        let entry = self
            .orders
            .get(&cid)
            .ok_or(OrderError::OrderNotFound(cid))?;
        if self.brackets.contains_key(&bracket.bracket_id)
            || self
                .brackets
                .values()
                .any(|b| b.entry.client_order_id == cid)
        {
            return Err(OrderError::InvalidBracket(format!(
                "bracket already attached for {cid}"
            )));
        }
        if bracket.entry_fill.is_none() && entry.filled_quantity.value() > Decimal::ZERO {
            return Err(OrderError::InvalidBracket(format!(
                "entry order {cid} already has fills; attach the bracket before fills"
            )));
        }
        self.brackets.insert(bracket.bracket_id.clone(), bracket);
        Ok(())
    }

    /// Borrow an attached bracket.
    #[must_use]
    pub fn bracket(&self, id: &BracketId) -> Option<&BracketOrder> {
        self.brackets.get(id)
    }

    fn open_bracket_views(&self) -> Vec<BracketView> {
        self.brackets
            .values()
            .filter(|b| !b.is_closed())
            .map(BracketOrder::view)
            .collect()
    }

    /// Route an applied entry-order fill into its bracket (if any). Fill
    /// replays are safe: the bracket dedupes by fill id.
    fn route_entry_fill(
        &mut self,
        fill: &FillReport,
        now: DateTime<Utc>,
    ) -> Result<(), OrderError> {
        match self
            .brackets
            .values_mut()
            .find(|b| b.entry.client_order_id == fill.client_order_id)
        {
            Some(bracket) => bracket.on_entry_fill(fill, now),
            None => Ok(()),
        }
    }

    /// Apply a validity expiry (day / IOC remainder): move an active order to
    /// `Expired`. Legal from `PendingNew`, `New` and `PartiallyFilled`.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown,
    /// [`OrderError::OrderNotActive`] when already terminal.
    pub fn expire_order(
        &mut self,
        client_order_id: &ClientOrderId,
        now: DateTime<Utc>,
    ) -> Result<OrderAck, OrderError> {
        let ack = self.terminate(client_order_id, OrderStatus::Expired, now)?;
        self.cancel_requested.remove(client_order_id);
        self.pending_replace.remove(client_order_id);
        Ok(ack)
    }

    /// Apply a broker / exchange rejection. Legal from `PendingNew` and `New`
    /// only: a partially filled order cannot be rejected.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown,
    /// [`OrderError::OrderNotActive`] when already terminal,
    /// [`OrderError::BrokerError`] for an illegal transition.
    pub fn reject_order(
        &mut self,
        client_order_id: &ClientOrderId,
        now: DateTime<Utc>,
    ) -> Result<OrderAck, OrderError> {
        let ack = self.terminate(client_order_id, OrderStatus::Rejected, now)?;
        self.pending_replace.remove(client_order_id);
        self.cancel_requested.remove(client_order_id);
        Ok(ack)
    }

    /// Apply a broker acknowledgement: `PendingNew -> New`. Any later state
    /// (a fill can land before the ack) is left unchanged, so a late or
    /// repeated ack is a no-op. Returns the state after the call.
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`] when unknown.
    pub fn acknowledge_order(
        &mut self,
        client_order_id: &ClientOrderId,
        now: DateTime<Utc>,
    ) -> Result<OrderStatus, OrderError> {
        let entry = self
            .orders
            .get_mut(client_order_id)
            .ok_or(OrderError::OrderNotFound(*client_order_id))?;
        if entry.state == OrderStatus::PendingNew {
            entry.state =
                OrderStateMachine::transition(entry.state, OrderStatus::New).map_err(|_| {
                    OrderError::BrokerError("illegal transition PendingNew -> New".into())
                })?;
            entry.touch(now);
        }
        Ok(entry.state)
    }

    /// Move an active order into the terminal state `to`.
    fn terminate(
        &mut self,
        client_order_id: &ClientOrderId,
        to: OrderStatus,
        now: DateTime<Utc>,
    ) -> Result<OrderAck, OrderError> {
        let entry = self
            .orders
            .get_mut(client_order_id)
            .ok_or(OrderError::OrderNotFound(*client_order_id))?;
        if entry.is_terminal() {
            return Err(OrderError::OrderNotActive {
                order_id: *client_order_id,
                status: entry.state,
            });
        }
        let from = entry.state;
        OrderStateMachine::transition(from, to).map_err(|_| {
            OrderError::BrokerError(format!("illegal transition {from:?} -> {to:?}"))
        })?;
        entry.state = to;
        entry.touch(now);
        if to == OrderStatus::Cancelled {
            self.counters.total_cancelled += 1;
        }
        Ok(OrderAck::new(
            entry.order_id.clone(),
            entry.client_order_uuid,
            to,
            now,
        ))
    }

    /// Process a broker fill: reconcile against the target quantity, update
    /// VWAP / fee accounting, and transition the state.
    ///
    /// Idempotent by `(client_order_id, fill_id)`: replays of broker execution
    /// reports after a reconnect return [`FillOutcome::Duplicate`] without
    /// mutation (gap 0017). A replay is matched on `fill_id` alone, never on its
    /// payload: broker streams derive ids from the cumulative filled quantity
    /// (`"{order_id}:{cumulative}"`), so a stream rebuilt after a restart re-sends
    /// the same id with the whole cumulative quantity, which must not be applied
    /// again. The duplicate check runs before the terminal check,
    /// so a replayed final fill on a `Filled` order is a `Duplicate`. Fills that
    /// would overshoot the target are rejected. All accounting is computed
    /// before any mutation (all-or-nothing).
    ///
    /// # Errors
    /// [`OrderError::OrderNotFound`], [`OrderError::OrderNotActive`],
    /// [`OrderError::InvalidParameters`] (empty fill id / non-positive fill),
    /// [`OrderError::FillExceedsTarget`], [`OrderError::TooManyFills`],
    /// [`OrderError::FillAccounting`].
    pub fn process_fill(
        &mut self,
        fill: &FillReport,
        now: DateTime<Utc>,
    ) -> Result<FillOutcome, OrderError> {
        let client_order_id = fill.client_order_id;
        let entry = self
            .orders
            .get_mut(&client_order_id)
            .ok_or(OrderError::OrderNotFound(client_order_id))?;
        if fill.fill_id.trim().is_empty() {
            return Err(OrderError::InvalidParameters);
        }
        if entry.exec_ids.contains(&fill.fill_id) {
            return Ok(FillOutcome::Duplicate { state: entry.state });
        }
        let late = matches!(entry.state, OrderStatus::Cancelled | OrderStatus::Expired);
        if entry.is_terminal() && !late {
            return Err(OrderError::OrderNotActive {
                order_id: client_order_id,
                status: entry.state,
            });
        }
        let fill_quantity = fill.quantity.value();
        if fill_quantity <= Decimal::ZERO {
            return Err(OrderError::InvalidParameters);
        }
        let old_filled = entry.filled_quantity.value();
        let projected = old_filled + fill_quantity;
        let target = entry.target_quantity.value();
        if projected > target {
            return Err(OrderError::FillExceedsTarget {
                order_id: client_order_id,
                target: entry.target_quantity,
                filled: Quantity::try_new(projected).expect("non-negative quantity"),
            });
        }
        if entry.exec_ids.len() >= MAX_FILLS_PER_ORDER {
            return Err(OrderError::TooManyFills {
                order_id: client_order_id,
                limit: MAX_FILLS_PER_ORDER,
            });
        }

        let accounting = || OrderError::FillAccounting {
            order_id: client_order_id,
        };
        let fill_price = fill.price.value();
        let new_avg = match entry.avg_fill_price {
            Some(old) if old_filled > Decimal::ZERO => {
                let notional = old
                    .value()
                    .checked_mul(old_filled)
                    .and_then(|n| {
                        fill_price
                            .checked_mul(fill_quantity)
                            .and_then(|m| n.checked_add(m))
                    })
                    .ok_or_else(accounting)?;
                notional.checked_div(projected).ok_or_else(accounting)?
            }
            _ => fill_price,
        };
        let new_avg = Price::try_new(new_avg).map_err(|_| accounting())?;
        let new_fees = entry
            .total_fees
            .checked_add(fill.fee)
            .map_err(|_| accounting())?;
        let new_commission = match &fill.fee_breakdown {
            Some(b) => entry
                .total_commission
                .checked_add(b.brokerage)
                .map_err(|_| accounting())?,
            None => entry.total_commission,
        };
        if new_fees.amount() < Decimal::ZERO || new_commission.amount() < Decimal::ZERO {
            return Err(accounting());
        }
        let new_qty = Quantity::try_new(projected).map_err(|_| accounting())?;
        let state = if late {
            entry.state
        } else {
            let to = if projected >= target {
                OrderStatus::Filled
            } else {
                OrderStatus::PartiallyFilled
            };
            let from = entry.state;
            OrderStateMachine::transition(from, to).map_err(|_| {
                OrderError::BrokerError(format!("illegal transition {from:?} -> {to:?}"))
            })?
        };

        entry.filled_quantity = new_qty;
        entry.avg_fill_price = Some(new_avg);
        entry.total_fees = new_fees;
        entry.total_commission = new_commission;
        entry.exec_ids.insert(fill.fill_id.clone());
        entry.touch(now);
        entry.state = state;
        let c = &mut self.counters;
        c.total_fees += fill.fee.amount();
        if let Some(b) = &fill.fee_breakdown {
            c.total_commission += b.brokerage.amount();
        }
        if !late && state == OrderStatus::Filled {
            c.total_filled += 1;
        }
        if late {
            return Ok(FillOutcome::LateFill {
                state,
                filled_quantity: new_qty,
            });
        }
        if state == OrderStatus::Filled {
            self.cancel_requested.remove(&client_order_id);
            self.pending_replace.remove(&client_order_id);
        }
        Ok(FillOutcome::Applied {
            state,
            fully_filled: state == OrderStatus::Filled,
        })
    }

    /// Borrow the tracked entry (VWAP, fees, applied exec ids) for an order.
    #[must_use]
    pub fn entry(&self, client_order_id: &ClientOrderId) -> Option<&OrderEntry> {
        self.orders.get(client_order_id)
    }

    /// Get the current state of an order.
    #[must_use]
    pub fn get_state(&self, client_order_id: &ClientOrderId) -> Option<OrderStatus> {
        self.orders.get(client_order_id).map(|e| e.state)
    }

    /// Get the cumulative filled quantity for an order.
    #[must_use]
    pub fn get_cumulative_fill(&self, client_order_id: &ClientOrderId) -> Option<Quantity> {
        self.orders.get(client_order_id).map(|e| e.filled_quantity)
    }

    /// Get the confirmed target quantity for an order.
    #[must_use]
    pub fn get_target_quantity(&self, client_order_id: &ClientOrderId) -> Option<Quantity> {
        self.orders.get(client_order_id).map(|e| e.target_quantity)
    }

    /// Check if an order is in a terminal state.
    #[must_use]
    pub fn is_terminal(&self, client_order_id: &ClientOrderId) -> bool {
        self.orders
            .get(client_order_id)
            .is_some_and(OrderEntry::is_terminal)
    }

    /// Get all client order IDs, ordered (BTreeMap iteration).
    #[must_use]
    pub fn all_order_ids(&self) -> Vec<ClientOrderId> {
        self.orders.keys().cloned().collect()
    }
}

// ———————————————————————————————————————————————————————————————————
// Pure validation and acknowledgement builders
// ———————————————————————————————————————————————————————————————————

/// Validate an order request against OMS sanity limits.
///
/// # Errors
/// - [`OrderError::InvalidParameters`] for a zero quantity.
/// - [`OrderError::QuantityExceedsLimit`] above [`MAX_QUANTITY_PER_ORDER`].
pub fn validate_order_request(request: &OrderRequest) -> Result<(), OrderError> {
    let qty = request.quantity.value();
    if qty <= Decimal::ZERO {
        return Err(OrderError::InvalidParameters);
    }
    let max = Decimal::from(MAX_QUANTITY_PER_ORDER);
    if qty > max {
        return Err(OrderError::QuantityExceedsLimit(request.quantity));
    }
    Ok(())
}

/// Validate order parameters against the per-order ceiling and the daily loss limit.
///
/// # Errors
/// - [`OrderError::QuantityExceedsLimit`] above [`MAX_QUANTITY_PER_ORDER`].
/// - [`OrderError::DailyLossLimitExceeded`] when `today_pnl < -max_loss`.
pub fn validate_order_params(
    qty: Quantity,
    today_pnl: Decimal,
    max_loss: Decimal,
) -> Result<(), OrderError> {
    let max = Decimal::from(MAX_QUANTITY_PER_ORDER);
    if qty.value() > max {
        return Err(OrderError::QuantityExceedsLimit(qty));
    }
    if today_pnl < -max_loss {
        return Err(OrderError::DailyLossLimitExceeded {
            today_pnl,
            max_loss,
        });
    }
    Ok(())
}

/// Validate an order request against the OMS context canvas (gap 0011):
/// the base [`validate_order_request`] checks plus the configurable
/// `OmsConfig` controls that the previous canvas types declared but never
/// enforced.
///
/// 1. **`max_quantity_per_order`** — the configured per-order ceiling
///    (stricter than [`MAX_QUANTITY_PER_ORDER`]).
/// 2. **`max_notional_per_order`** — reference price (ask for a buy, bid for
///    a sell, else last) × quantity, checked against the configured ceiling.
/// 3. **`price_collar_bps`** — the worst-case band-edge fill (ask for a buy,
///    bid for a sell) must stay within `reference ± collar` of the last
///    price, mirroring the `tantra-risk` price-collar contract
///    (`docs/design/0002-reduce-only-contract.md`).
/// 4. **`max_daily_loss`** — `PortfolioRiskState::today_pnl` below
///    `-max_daily_loss` refuses the order.
///
/// When `market` is supplied it must be for the request's instrument,
/// otherwise the request is rejected ([`OrderError::InvalidParameters`]).
///
/// # Errors
/// - [`OrderError::InvalidParameters`] for a zero quantity or a market-data
///   snapshot of a different instrument.
/// - [`OrderError::QuantityExceedsLimit`] above the configured ceiling.
/// - [`OrderError::NotionalExceedsLimit`] above the configured notional cap.
/// - [`OrderError::PriceCollarViolation`] outside the configured collar.
/// - [`OrderError::DailyLossLimitExceeded`] on the daily-loss breach.
pub fn validate_order_against_context(
    request: &OrderRequest,
    config: &OmsConfig,
    market: Option<&MarketData>,
    risk: Option<&PortfolioRiskState>,
) -> Result<(), OrderError> {
    validate_order_request(request)?;

    let qty = request.quantity.value();
    if let Some(max_qty) = config.max_quantity_per_order
        && qty > max_qty.value()
    {
        return Err(OrderError::QuantityExceedsLimit(request.quantity));
    }

    if let Some(md) = market {
        if md.instrument != request.instrument {
            return Err(OrderError::InvalidParameters);
        }
        if let Some(max_notional) = config.max_notional_per_order {
            let reference = match request.side {
                OrderSide::Buy => {
                    if md.ask.value() > Decimal::ZERO {
                        md.ask.value()
                    } else {
                        md.last.value()
                    }
                }
                OrderSide::Sell => {
                    if md.bid.value() > Decimal::ZERO {
                        md.bid.value()
                    } else {
                        md.last.value()
                    }
                }
            };
            let notional = reference * qty;
            if notional > max_notional {
                return Err(OrderError::NotionalExceedsLimit {
                    notional,
                    max: max_notional,
                });
            }
        }
        if let Some(collar_bps) = config.price_collar_bps
            && collar_bps > 0
            && md.last.value() > Decimal::ZERO
        {
            let reference = md.last.value();
            let band_edge = match request.side {
                OrderSide::Buy => {
                    if md.ask.value() > Decimal::ZERO {
                        md.ask.value()
                    } else {
                        reference
                    }
                }
                OrderSide::Sell => {
                    if md.bid.value() > Decimal::ZERO {
                        md.bid.value()
                    } else {
                        reference
                    }
                }
            };
            let max_move = reference * Decimal::from(collar_bps) / Decimal::from(10_000);
            if (band_edge - reference).abs() > max_move {
                return Err(OrderError::PriceCollarViolation {
                    requested: band_edge,
                    reference,
                    collar_bps,
                });
            }
        }
    }

    if let Some(r) = risk
        && let Some(max_loss) = config.max_daily_loss
        && r.today_pnl.amount() < -max_loss.amount()
    {
        return Err(OrderError::DailyLossLimitExceeded {
            today_pnl: r.today_pnl.amount(),
            max_loss: max_loss.amount(),
        });
    }

    Ok(())
}

/// Deterministic platform order ID: `OMS-<client correlation uuid>`.
#[must_use]
pub fn platform_order_id(client_order_uuid: Uuid) -> String {
    format!("OMS-{client_order_uuid}")
}

/// Core order-acknowledgement construction (formerly the private
/// `_build_order_ack_inner`).
///
/// The acknowledged status is always [`OrderStatus::PendingNew`]: submission
/// registers the order as locally pending; the broker acknowledgement is a
/// separate lifecycle event.
///
/// # Errors
/// Propagates [`validate_order_request`] rejections.
pub fn submit_order(request: &OrderRequest, now: DateTime<Utc>) -> Result<OrderAck, OrderError> {
    validate_order_request(request)?;
    Ok(build_order_ack(request, now))
}

/// Build the deterministic acknowledgement for a validated request.
///
/// No clock and no UUID minting happen here: the order ID derives from the
/// request's correlation UUID and `now` is the caller-supplied timestamp.
#[must_use]
pub fn build_order_ack(request: &OrderRequest, now: DateTime<Utc>) -> OrderAck {
    let client_order_uuid = request.client_order_id.as_uuid();
    OrderAck::new(
        platform_order_id(client_order_uuid),
        client_order_uuid,
        OrderStatus::PendingNew,
        now,
    )
}

/// Validate a fill report's sanity before reconciliation.
///
/// # Errors
/// - [`OrderError::InvalidParameters`] for a zero fill or negative commission.
pub fn validate_fill_report(
    fill_quantity: Quantity,
    commission: Money,
    _fees: Money,
) -> Result<(), OrderError> {
    if fill_quantity.value() <= Decimal::ZERO {
        return Err(OrderError::InvalidParameters);
    }
    if commission.amount() < Decimal::ZERO {
        return Err(OrderError::InvalidParameters);
    }
    Ok(())
}
