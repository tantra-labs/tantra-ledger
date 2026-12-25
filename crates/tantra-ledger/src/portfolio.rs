//! # व्यापार・पोर्टफोलियो tantra-ledger-portfolio
//!
//! Pure portfolio valuation (ADR 0032, ROADMAP E13). Uses the canonical
//! [`tantra_core`] types for Decimal-accurate valuation.
//!
//! No clock and no I/O — the caller stamps `as_of`/`now`/timestamps so the same
//! positions and marks always give a byte-identical snapshot, and the server, a
//! backtest and the browser agree. The engine never places an order: a
//! portfolio is research and presentation, fed by fills and marks (ADR 0032 §7).
//!
//! # Migration notes (Tier 1B, `honba-kokoro-portfolio` → `tantra-ledger-portfolio`)
//!
//! - The duplicated local `PositionSide` was deleted; the canonical
//!   `tantra_core::PositionSide` is used (and re-exported) instead.
//! - `Fitolot` / `CostBasisLot` were deleted and replaced by the canonical
//!   [`TaxLot`] value object plus the [`MatchedLot`] result and [`LotFill`]
//!   matching-input types; the FIFO matching logic now lives *on the
//!   aggregate* ([`AccountState::match_lots`]) instead of in a repository.
//! - [`HeldPosition`] carries `realized_pnl` and `updated_at` so aggregates can
//!   maintain their own invariants without a repository rewriting them.
//! - [`value`] lost its nonsense parameters (`_as_of: &chrono::Utc`,
//!   `_cash_flow: i64`) and now computes the market value, unrealized and
//!   realized PnL it documents.
//! - The orphaned legacy modules (`engine.rs`, `error.rs`, `marks.rs`,
//!   `state.rs` referencing `honba_entities` / `honba_messages`) were **not**
//!   migrated: they reference dependencies that were never in this crate's
//!   manifest and are superseded by the canonical `tantra-core` portfolio wire
//!   types.

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Utc, Weekday};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

/// Re-export the canonical kernel vocabulary at the crate root so downstream
/// gates import only this crate.
pub use tantra_core::{
    AccountId, Currency, InstrumentId, Money, OrderSide, PositionSide, Price, Quantity,
};

/// Indian clearing calendar for NSE/BSE trading and settlement holidays.
/// Determines valid trading days and settlement days (T+1).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(into = "CalendarSnapshot", try_from = "CalendarSnapshot")]
pub struct ClearingCalendar {
    /// Trading holidays (non-business days when markets are closed)
    trading_holidays: HashMap<i32, Vec<NaiveDate>>,
    /// Settlement holidays (when clearing corporation doesn't settle)
    settlement_holidays: HashMap<i32, Vec<NaiveDate>>,
}

impl ClearingCalendar {
    /// Create a new clearing calendar with **no** hardcoded holiday table:
    /// an empty, weekend-only calendar.
    ///
    /// Real exchange holidays are *reference data*, not domain logic, so they
    /// are injected by the caller via [`ClearingCalendar::with_holidays`]. The
    /// data owner is `tantra-data` (see
    /// `tantra-data/docs/gaps/0015-nse-trading-holiday-provider.md`); the
    /// consumer & provider of this calendar is the runtime backtesting
    /// `NseTradingCalendar`, which seeds the real NSE holidays (gap 0007).
    pub fn new() -> Self {
        Self::with_holidays(&[])
    }

    /// Build a clearing calendar from an injected list of holiday dates,
    /// instead of this crate's own hardcoded NSE table (used by `new()`).
    ///
    /// This lets the real exchange holiday *data* stay owned elsewhere
    /// (e.g. a backtesting `NseTradingCalendar`, which seeds real NSE holidays
    /// and Muhurat trading sessions) without this crate taking a dependency in
    /// that direction or duplicating a potentially-diverging copy of the same
    /// table. Weekend exclusion still applies on top of the injected list.
    /// Settlement holidays are treated identically to trading holidays,
    /// same as `new()`.
    pub fn with_holidays(holidays: &[NaiveDate]) -> Self {
        let mut cal = Self {
            trading_holidays: HashMap::new(),
            settlement_holidays: HashMap::new(),
        };
        for &date in holidays {
            cal.trading_holidays
                .entry(date.year())
                .or_default()
                .push(date);
        }
        cal.settlement_holidays = cal.trading_holidays.clone();
        cal
    }

    /// Check if a date is a trading day (not weekend, not holiday).
    pub fn is_trading_day(&self, date: NaiveDate) -> bool {
        if date.weekday() == Weekday::Sat || date.weekday() == Weekday::Sun {
            return false;
        }
        if let Some(holidays) = self.trading_holidays.get(&date.year())
            && holidays.contains(&date)
        {
            return false;
        }
        true
    }

    /// Check if a date is a settlement day (clearing corporation operational).
    pub fn is_settlement_day(&self, date: NaiveDate) -> bool {
        // Settlement happens on business days (Mon-Fri) excluding settlement holidays
        if date.weekday() == Weekday::Sat || date.weekday() == Weekday::Sun {
            return false;
        }
        if let Some(holidays) = self.settlement_holidays.get(&date.year())
            && holidays.contains(&date)
        {
            return false;
        }
        true
    }

    /// Calculate settlement date for a trade date (T+1 business day).
    /// If T+1 is not a settlement day, move to next settlement day.
    pub fn settlement_date(&self, trade_date: NaiveDate) -> NaiveDate {
        let mut settle = trade_date + chrono::Duration::days(1);
        while !self.is_settlement_day(settle) {
            settle += chrono::Duration::days(1);
        }
        settle
    }

    /// Get the next trading day after a given date.
    pub fn next_trading_day(&self, date: NaiveDate) -> NaiveDate {
        let mut next = date + chrono::Duration::days(1);
        while !self.is_trading_day(next) {
            next += chrono::Duration::days(1);
        }
        next
    }

    /// Get the previous trading day before a given date.
    pub fn prev_trading_day(&self, date: NaiveDate) -> NaiveDate {
        let mut prev = date - chrono::Duration::days(1);
        while !self.is_trading_day(prev) {
            prev -= chrono::Duration::days(1);
        }
        prev
    }
}

/// Canonical product taxonomy, owned by `tantra-core` (workspace gap 0014).
pub use tantra_core::Product;

/// A settlement instruction for a single trade.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettlementInstruction {
    pub trade_id: String,
    pub instrument: InstrumentId,
    pub side: PositionSide,
    pub quantity: Quantity,
    pub price: Price,
    pub product: Product,
    pub trade_date: NaiveDate,
    pub settle_date: NaiveDate,
    pub account_id: String,
    pub cash_flow: Money, // Negative = pay, Positive = receive
}

/// Unsettled position tracking (securities pending Demat credit/debit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnsettledPosition {
    pub instrument: InstrumentId,
    pub side: PositionSide,
    pub quantity: Quantity,
    pub settle_date: NaiveDate,
    pub trade_id: String,
}

/// Demat holding state: free (available) vs blocked (pending settlement).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(into = "DematSnapshot", try_from = "DematSnapshot")]
pub struct DematHoldings {
    /// Free holdings available for trading/transfer
    pub free: HashMap<InstrumentId, Quantity>,
    /// Blocked holdings pending settlement (T+1 delivery)
    pub blocked: HashMap<InstrumentId, Quantity>,
    /// Unsettled receivables (cash/securities to be received on settle_date)
    pub unsettled_receivables: Vec<UnsettledPosition>,
    /// Unsettled payables (cash/securities to be paid on settle_date)
    pub unsettled_payables: Vec<UnsettledPosition>,
}

impl DematHoldings {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add free holdings (e.g., after settlement completes).
    pub fn add_free(&mut self, instrument: InstrumentId, qty: Quantity) {
        let current = self
            .free
            .get(&instrument)
            .copied()
            .unwrap_or(Quantity::ZERO);
        self.free.insert(
            instrument,
            Quantity::try_new(current.value() + qty.value()).expect("non-negative quantity"),
        );
    }

    /// Remove free holdings (e.g., for sell order).
    pub fn remove_free(&mut self, instrument: &InstrumentId, qty: Quantity) -> Result<(), String> {
        let current = self.free.get(instrument).copied().unwrap_or(Quantity::ZERO);
        if current.value() < qty.value() {
            return Err("Insufficient free holdings".to_string());
        }
        self.free.insert(
            instrument.clone(),
            Quantity::try_new(current.value() - qty.value()).expect("non-negative quantity"),
        );
        Ok(())
    }

    /// Block holdings for pending settlement (buy trade executed).
    pub fn block_for_settlement(
        &mut self,
        instrument: InstrumentId,
        qty: Quantity,
        settle_date: NaiveDate,
        trade_id: String,
    ) {
        let current = self
            .blocked
            .get(&instrument)
            .copied()
            .unwrap_or(Quantity::ZERO);
        self.blocked.insert(
            instrument.clone(),
            Quantity::try_new(current.value() + qty.value()).expect("non-negative quantity"),
        );
        self.unsettled_receivables.push(UnsettledPosition {
            instrument,
            side: PositionSide::Long,
            quantity: qty,
            settle_date,
            trade_id,
        });
    }

    /// Unblock and move to free after settlement completes.
    pub fn settle_receivable(
        &mut self,
        instrument: &InstrumentId,
        qty: Quantity,
    ) -> Result<(), String> {
        let blocked = self
            .blocked
            .get(instrument)
            .copied()
            .unwrap_or(Quantity::ZERO);
        if blocked.value() < qty.value() {
            return Err("Insufficient blocked holdings to settle".to_string());
        }
        self.blocked.insert(
            instrument.clone(),
            Quantity::try_new(blocked.value() - qty.value()).expect("non-negative quantity"),
        );
        self.add_free(instrument.clone(), qty);

        // Remove from unsettled receivables
        self.unsettled_receivables
            .retain(|u| u.instrument != *instrument || u.quantity.value() != qty.value());
        Ok(())
    }

    /// Get total holdings (free + blocked) for an instrument.
    pub fn total_holdings(&self, instrument: &InstrumentId) -> Quantity {
        let free = self.free.get(instrument).copied().unwrap_or(Quantity::ZERO);
        let blocked = self
            .blocked
            .get(instrument)
            .copied()
            .unwrap_or(Quantity::ZERO);
        Quantity::try_new(free.value() + blocked.value()).expect("non-negative quantity")
    }

    /// Get free (tradable) holdings for an instrument.
    pub fn free_holdings(&self, instrument: &InstrumentId) -> Quantity {
        self.free.get(instrument).copied().unwrap_or(Quantity::ZERO)
    }
}

/// Result of processing fill-based settlements.
#[derive(Debug, Clone)]
pub struct FillSettlementResult {
    pub settled_count: usize,
    pub failed_count: usize,
    pub cash_flow: Money,
    pub securities_moved: Vec<InstrumentId>,
    pub errors: Vec<String>,
}

impl Default for FillSettlementResult {
    fn default() -> Self {
        Self {
            settled_count: 0,
            failed_count: 0,
            cash_flow: Money::inr(Decimal::ZERO),
            securities_moved: Vec::new(),
            errors: Vec::new(),
        }
    }
}

impl FillSettlementResult {
    pub fn is_successful(&self) -> bool {
        self.failed_count == 0
    }
}

/// Settlement engine for T+1 Demat delivery.
pub struct SettlementEngine {
    calendar: ClearingCalendar,
}

impl Default for SettlementEngine {
    fn default() -> Self {
        Self::new(ClearingCalendar::new())
    }
}

impl SettlementEngine {
    pub fn new(calendar: ClearingCalendar) -> Self {
        Self { calendar }
    }

    /// Generate settlement instructions from a fill.
    pub fn create_instruction(&self, fill: &Fill, account_id: String) -> SettlementInstruction {
        let trade_date = fill.timestamp.date_naive();
        let settle_date = if fill.product.requires_settlement() {
            self.calendar.settlement_date(trade_date)
        } else {
            trade_date // Intraday settles same day
        };

        let cash_flow = if fill.side == PositionSide::Long {
            // Buyer pays
            Money::inr(-(fill.price.value() * fill.quantity.value()))
        } else {
            // Seller receives
            Money::inr(fill.price.value() * fill.quantity.value())
        };

        SettlementInstruction {
            trade_id: fill.trade_id.clone(),
            instrument: fill.instrument.clone(),
            side: fill.side,
            quantity: fill.quantity,
            price: fill.price,
            product: fill.product,
            trade_date,
            settle_date,
            account_id,
            cash_flow,
        }
    }

    /// Process settlements for a given date.
    /// Moves securities from blocked to free, processes cash flows.
    pub fn process_settlements(
        &self,
        holdings: &mut DematHoldings,
        instructions: &[SettlementInstruction],
        current_date: NaiveDate,
    ) -> FillSettlementResult {
        let mut result = FillSettlementResult::default();

        for instr in instructions {
            if instr.settle_date <= current_date && instr.product.requires_settlement() {
                match self.settle_instruction(holdings, instr) {
                    Ok(cash_delta) => {
                        result.settled_count += 1;
                        // Currency-checked sum: the first settlement fixes the
                        // currency; a later mismatch is recorded, not relabelled.
                        // (Side effects already happened, so not counted failed.)
                        if result.settled_count == 1 {
                            result.cash_flow = cash_delta;
                        } else {
                            match result.cash_flow.checked_add(cash_delta) {
                                Ok(sum) => result.cash_flow = sum,
                                Err(e) => result
                                    .errors
                                    .push(format!("Trade {}: {}", instr.trade_id, e)),
                            }
                        }
                        result.securities_moved.push(instr.instrument.clone());
                    }
                    Err(e) => {
                        result.failed_count += 1;
                        result
                            .errors
                            .push(format!("Trade {}: {}", instr.trade_id, e));
                    }
                }
            }
        }

        result
    }

    /// Settle a single instruction.
    fn settle_instruction(
        &self,
        holdings: &mut DematHoldings,
        instr: &SettlementInstruction,
    ) -> Result<Money, String> {
        if instr.side == PositionSide::Long {
            // Buyer: receive securities, cash already blocked/paid
            holdings.settle_receivable(&instr.instrument, instr.quantity)?;
        } else {
            // Seller: deliver securities (already blocked at trade time)
            // For sellers, we track the delivery obligation
            holdings.remove_free(&instr.instrument, instr.quantity)?;
        }
        Ok(instr.cash_flow)
    }
}

/// A fill event from the broker/execution layer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fill {
    pub trade_id: String,
    pub instrument: InstrumentId,
    pub side: PositionSide,
    pub quantity: Quantity,
    pub price: Price,
    pub product: Product,
    pub timestamp: DateTime<Utc>,
    pub account_id: String,
}

/// A holding of an instrument at a given side and quantity.
///
/// The aggregate carries its own PnL bookkeeping: `realized_pnl` accumulates
/// through [`AccountState::match_lots`] and `updated_at` records the last
/// transition time *injected by the caller* — never minted internally, so the
/// same fill stream replays byte-identically.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeldPosition {
    pub instrument: InstrumentId,
    pub side: PositionSide,
    pub quantity: Quantity,
    pub entry_price: Price,
    /// FIFO lot tracking: entry lot IDs for realized PnL computation
    pub entry_lot_ids: Vec<tantra_core::LotId>,
    /// Entry date for T+1 settlement and tax holding-period tracking
    pub entry_date: NaiveDate,
    /// Realized PnL accumulated for this position (INR).
    pub realized_pnl: Money,
    /// Last update timestamp, injected by the caller. Defaults to the Unix
    /// epoch meaning "not yet stamped".
    pub updated_at: DateTime<Utc>,
}

pub use tantra_core::{MatchedLot, TaxLot};

/// Seconds east of UTC for Indian Standard Time (UTC+05:30).
pub const IST_OFFSET_SECS: i32 = 19_800;

fn ist_offset() -> FixedOffset {
    FixedOffset::east_opt(IST_OFFSET_SECS).unwrap_or_else(|| FixedOffset::east_opt(0).expect("utc"))
}

/// Result of [`AccountState::match_lots_with_remainder`].
#[derive(Debug, Clone, PartialEq)]
pub struct LotMatch {
    /// Per-lot FIFO matches.
    pub matched: Vec<MatchedLot>,
    /// Fill quantity that matched no lot (never negative).
    pub unmatched_quantity: Quantity,
}

/// The matching input for [`AccountState::match_lots`]: the slice of a fill
/// report the FIFO engine actually needs (the projection repositories use).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LotFill {
    /// Traded instrument.
    pub instrument: InstrumentId,
    /// Order side of the fill (Buy closes Shorts, Sell closes Longs).
    pub side: OrderSide,
    /// Exact execution price.
    pub price: Price,
    /// Executed quantity.
    pub quantity: Quantity,
    /// Execution timestamp injected by the caller.
    pub timestamp: DateTime<Utc>,
}

impl HeldPosition {
    pub fn new(
        instrument_id: InstrumentId,
        side: PositionSide,
        qty: Quantity,
        price: Price,
        entry_date: NaiveDate,
    ) -> Self {
        Self {
            instrument: instrument_id,
            side,
            quantity: qty,
            entry_price: price,
            entry_lot_ids: vec![],
            entry_date,
            realized_pnl: Money::inr(Decimal::ZERO),
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
        }
    }

    /// Replace the entry date supplied at construction.
    pub fn with_entry_date(mut self, entry_date: NaiveDate) -> Self {
        self.entry_date = entry_date;
        self
    }

    /// Override the default `updated_at` epoch stamp.
    pub fn with_updated_at(mut self, updated_at: DateTime<Utc>) -> Self {
        self.updated_at = updated_at;
        self
    }
}

/// Wire contract version for [`CorporateAction`] payloads (bumped to 2 when
/// required `instrument: InstrumentId` scoping and rupee `Money` dividends
/// replaced unscoped / `i64` paise payloads; see gap 0014).
pub const CORPORATE_ACTION_WIRE_VERSION: u32 = 2;

/// Deterministic SHA-256 identifier for a [`CorporateAction`], derived from
/// `(instrument, kind, ex_date)` (and `new_instrument` for demergers).
///
/// Used by [`AccountState::applied_corporate_actions`] for idempotent
/// application and by [`adjust_lot_for_demerger`] to build collision-free
/// demerger lot IDs (`{lot_id}:DM:{action_id}`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActionId(String);

impl ActionId {
    /// Derive the deterministic [`ActionId`] for a [`CorporateAction`].
    pub fn from_action(action: &CorporateAction) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"CA_V2:");
        let inst = action.instrument();
        hasher.update(inst.exchange().as_str().as_bytes());
        hasher.update(b":");
        hasher.update(inst.symbol().as_bytes());
        hasher.update(b":");
        match action {
            CorporateAction::Split { ex_date, .. } => {
                hasher.update(b"SPLIT:");
                hasher.update(ex_date.to_string().as_bytes());
            }
            CorporateAction::Bonus { ex_date, .. } => {
                hasher.update(b"BONUS:");
                hasher.update(ex_date.to_string().as_bytes());
            }
            CorporateAction::Dividend { ex_date, .. } => {
                hasher.update(b"DIVIDEND:");
                hasher.update(ex_date.to_string().as_bytes());
            }
            CorporateAction::Allotment {
                account,
                quantity,
                ex_date,
                ..
            } => {
                hasher.update(b"ALLOTMENT:");
                hasher.update(ex_date.to_string().as_bytes());
                hasher.update(b":");
                hasher.update(account.0.as_bytes());
                hasher.update(b":");
                hasher.update(quantity.value().to_string().as_bytes());
            }
            CorporateAction::Demerger {
                new_instrument,
                ex_date,
                ..
            } => {
                hasher.update(b"DEMERGER:");
                hasher.update(ex_date.to_string().as_bytes());
                hasher.update(b":");
                hasher.update(new_instrument.exchange().as_str().as_bytes());
                hasher.update(b":");
                hasher.update(new_instrument.symbol().as_bytes());
            }
        }
        Self(format!("{:x}", hasher.finalize()))
    }

    /// Borrow the canonical lowercase-hex digest string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ActionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ActionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Corporate action type for Indian equities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CorporateAction {
    /// Stock split: e.g., 1:2 means 1 share becomes 2 shares, price halves
    /// ratio_numerator : ratio_denominator (e.g., 2:1 split = 2/1)
    Split {
        instrument: InstrumentId,
        ratio_numerator: u64,
        ratio_denominator: u64,
        ex_date: NaiveDate,
    },
    /// Bonus issue: e.g., 1:1 bonus means 1 free share for every 1 held
    /// Similar to split but no price change on ex-date (price adjusts by market)
    Bonus {
        instrument: InstrumentId,
        ratio_numerator: u64,
        ratio_denominator: u64,
        ex_date: NaiveDate,
    },
    /// Cash dividend per share (in major currency units, e.g. INR rupees)
    /// Does not affect position quantity, but generates cash income
    Dividend {
        instrument: InstrumentId,
        amount_per_share: Money,
        ex_date: NaiveDate,
        record_date: NaiveDate,
        payment_date: NaiveDate,
    },
    /// Demerger/spin-off: new instrument received proportionally
    /// allocation_ratio: how many new shares per old share (e.g., 1:1 = 1/1)
    Demerger {
        instrument: InstrumentId,
        new_instrument: InstrumentId,
        allocation_numerator: u64,
        allocation_denominator: u64,
        cost_basis_allocation_pct: Decimal, // % of original cost basis allocated to new instrument
        ex_date: NaiveDate,
    },
    /// Free allotment of shares to one account (e.g. an IPO or ESOP grant).
    /// Opens a zero-cost lot; no cash moves and no journal transaction is
    /// posted (the gain is taxed at sale).
    Allotment {
        account: AccountId,
        instrument: InstrumentId,
        quantity: Quantity,
        ex_date: NaiveDate,
    },
}

impl CorporateAction {
    /// Target instrument affected by this corporate action.
    pub fn instrument(&self) -> &InstrumentId {
        match self {
            CorporateAction::Split { instrument, .. }
            | CorporateAction::Bonus { instrument, .. }
            | CorporateAction::Dividend { instrument, .. }
            | CorporateAction::Allotment { instrument, .. }
            | CorporateAction::Demerger { instrument, .. } => instrument,
        }
    }

    /// Get the ex-date of the corporate action.
    pub fn ex_date(&self) -> NaiveDate {
        match self {
            CorporateAction::Split { ex_date, .. }
            | CorporateAction::Bonus { ex_date, .. }
            | CorporateAction::Dividend { ex_date, .. }
            | CorporateAction::Allotment { ex_date, .. }
            | CorporateAction::Demerger { ex_date, .. } => *ex_date,
        }
    }

    /// Deterministic identifier for idempotent application and demerger lot IDs.
    pub fn action_id(&self) -> ActionId {
        ActionId::from_action(self)
    }
}

/// Adjust position for a stock split.
/// Quantity multiplies by ratio, entry price divides by ratio.
/// FIFO lot quantities and prices are adjusted proportionally.
pub fn adjust_for_split(pos: &mut HeldPosition, ratio_numerator: u64, ratio_denominator: u64) {
    if ratio_numerator == 0 || ratio_denominator == 0 {
        return; // Invalid ratio, no adjustment
    }

    let ratio = Decimal::from(ratio_numerator) / Decimal::from(ratio_denominator);

    // Adjust quantity
    pos.quantity = Quantity::try_new(pos.quantity.value() * ratio).expect("non-negative quantity");

    // Adjust entry price (inverse of quantity ratio)
    let new_entry_price = pos.entry_price.value() / ratio;
    pos.entry_price = Price::try_new(new_entry_price).expect("non-negative price");

    // FIFO lot IDs remain the same (they track the same lots, just adjusted)
    // Note: In a full implementation with individual lot tracking, each lot would be adjusted
}

/// Adjust position for a bonus issue.
/// Similar to split: quantity increases, cost basis per share decreases.
/// The key difference: bonus shares are received free, so total cost basis remains the same.
pub fn adjust_for_bonus(pos: &mut HeldPosition, ratio_numerator: u64, ratio_denominator: u64) {
    if ratio_numerator == 0 || ratio_denominator == 0 {
        return;
    }

    let ratio = Decimal::from(ratio_numerator) / Decimal::from(ratio_denominator);

    // Adjust quantity (increase by bonus ratio)
    pos.quantity = Quantity::try_new(pos.quantity.value() * (Decimal::ONE + ratio))
        .expect("non-negative quantity");

    // Adjust entry price to keep total cost basis constant
    // New cost basis per share = old_total_cost / new_total_qty
    // = (old_price * old_qty) / (old_qty * (1 + ratio))
    // = old_price / (1 + ratio)
    let new_entry_price = pos.entry_price.value() / (Decimal::ONE + ratio);
    pos.entry_price = Price::try_new(new_entry_price).expect("non-negative price");

    // FIFO lot IDs remain the same
}

/// Record a dividend payment from a per-share `Money` distribution (e.g. INR rupees).
/// Dividends don't affect position quantity or cost basis.
/// Returns the dividend income amount for the given position quantity.
pub fn record_dividend(pos: &HeldPosition, amount_per_share: Money) -> Money {
    let per_share = amount_per_share.amount().max(Decimal::ZERO);
    Money::new(
        per_share * pos.quantity.value(),
        amount_per_share.currency(),
    )
}

/// Adjust position for a demerger/spin-off.
/// Creates a new position for the spun-off instrument with collision-free
/// `{lot_id}:DM:{action_id}` entry lot references.
/// Original position's cost basis is split between old and new instruments.
pub fn adjust_for_demerger(
    pos: &HeldPosition,
    new_instrument: InstrumentId,
    allocation_numerator: u64,
    allocation_denominator: u64,
    cost_basis_allocation_pct: Decimal,
    action_id: &ActionId,
) -> Option<HeldPosition> {
    if allocation_numerator == 0 || allocation_denominator == 0 {
        return None;
    }

    let allocation_ratio =
        Decimal::from(allocation_numerator) / Decimal::from(allocation_denominator);

    // Calculate quantity for new instrument
    let new_qty = pos.quantity.value() * allocation_ratio;
    if new_qty <= Decimal::ZERO {
        return None;
    }

    // Allocate cost basis: new instrument gets a percentage of original cost basis
    // Old instrument retains (1 - allocation_pct) of cost basis
    let new_entry_price = pos.entry_price.value() * cost_basis_allocation_pct / allocation_ratio;

    // Create new position for demerged entity
    Some(HeldPosition {
        instrument: new_instrument,
        side: pos.side,
        quantity: Quantity::try_new(new_qty).expect("non-negative quantity"),
        entry_price: Price::try_new(new_entry_price).expect("non-negative price"),
        entry_lot_ids: pos
            .entry_lot_ids
            .iter()
            .map(|id| tantra_core::LotId::new(format!("{id}:DM:{action_id}")))
            .collect(),
        entry_date: pos.entry_date,
        realized_pnl: Money::inr(Decimal::ZERO),
        updated_at: pos.updated_at,
    })
}

/// Adjust a single FIFO [`TaxLot`] for a stock split.
///
/// Each lot's `quantity` and `remaining_quantity` are scaled by
/// `numerator / denominator` and its `entry_price` is divided by the same
/// ratio, preserving the lot's total cost basis exactly (zero-float Decimal
/// arithmetic). This is the per-lot counterpart of [`adjust_for_split`]: the
/// aggregate helper is a projection over the adjusted lot book.
pub fn adjust_lot_for_split(lot: &mut TaxLot, ratio_numerator: u64, ratio_denominator: u64) {
    if ratio_numerator == 0 || ratio_denominator == 0 {
        return; // Invalid ratio, no adjustment
    }
    let ratio = Decimal::from(ratio_numerator) / Decimal::from(ratio_denominator);
    lot.quantity = Quantity::try_new(lot.quantity.value() * ratio).expect("non-negative quantity");
    lot.remaining_quantity =
        Quantity::try_new(lot.remaining_quantity.value() * ratio).expect("non-negative quantity");
    lot.entry_price = Price::try_new(lot.entry_price.value() / ratio).expect("non-negative price");
}

/// Adjust a single FIFO [`TaxLot`] for a bonus issue.
///
/// The lot receives `numerator / denominator` free shares for every share it
/// holds: quantity and remaining quantity scale by `1 + ratio`, and the entry
/// price is divided by the same factor so the lot's total cost basis is
/// unchanged. Per-lot counterpart of [`adjust_for_bonus`].
pub fn adjust_lot_for_bonus(lot: &mut TaxLot, ratio_numerator: u64, ratio_denominator: u64) {
    if ratio_numerator == 0 || ratio_denominator == 0 {
        return;
    }
    let ratio = Decimal::from(ratio_numerator) / Decimal::from(ratio_denominator);
    let multiplier = Decimal::ONE + ratio;
    lot.quantity =
        Quantity::try_new(lot.quantity.value() * multiplier).expect("non-negative quantity");
    lot.remaining_quantity = Quantity::try_new(lot.remaining_quantity.value() * multiplier)
        .expect("non-negative quantity");
    lot.entry_price =
        Price::try_new(lot.entry_price.value() / multiplier).expect("non-negative price");
}

/// Fractional-share policy applied by the `*_with_policy` corporate-action
/// helpers (gap 0021).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CorporateActionRounding {
    /// Keep exact `Decimal` fractional quantities (legacy behaviour).
    #[default]
    Exact,
    /// Floor holdings to whole shares; the fraction becomes a [`CashInLieu`].
    FloorWholeShares,
}

/// Fractional entitlement liquidated as a cash event. The caller supplies the
/// cash price later; `basis` is the cost basis attributable to the fraction,
/// so retained lot basis plus `basis` equals the pre-flooring lot basis.
#[derive(Debug, Clone, PartialEq)]
pub struct CashInLieu {
    pub lot_id: tantra_core::LotId,
    pub instrument: InstrumentId,
    pub fractional_quantity: Quantity,
    pub basis: Money,
}

/// Floor a lot to whole shares with exact cost basis (gap 0021).
///
/// With `old` the lot before flooring, the retained `cost_basis` is
/// `old.basis_of(floor(quantity))` and the cash-in-lieu `basis` is
/// `old.basis_of(remaining) - old.basis_of(floor(remaining))`, both in the
/// lot's currency. For an unmatched lot (`remaining == quantity`) retained
/// basis plus cash basis equals the old `cost_basis` exactly; for a partially
/// matched lot the new remaining basis plus cash basis is within one minor
/// unit of the old remaining basis.
fn floor_lot_remainder(lot: &mut TaxLot, policy: CorporateActionRounding) -> Option<CashInLieu> {
    if policy == CorporateActionRounding::Exact {
        return None;
    }
    let old = lot.clone();
    let exact_remaining = old.remaining_quantity.value();
    let floored = exact_remaining.floor();
    let fraction = exact_remaining - floored;
    let floored_quantity = old.quantity.value().floor();
    lot.quantity = Quantity::try_new(floored_quantity).expect("non-negative quantity");
    if let Ok(basis) = old.basis_of(lot.quantity) {
        lot.cost_basis = basis;
    }
    if fraction.is_zero() {
        return None;
    }
    let currency = old.cost_basis.currency();
    let floored_qty = Quantity::try_new(floored).expect("non-negative quantity");
    let cash_basis = old
        .basis_of(old.remaining_quantity)
        .and_then(|all| {
            old.basis_of(floored_qty)
                .and_then(|kept| all.checked_sub(kept))
        })
        .unwrap_or_else(|_| Money::zero(currency));
    lot.remaining_quantity = floored_qty;
    if !floored_quantity.is_zero() {
        lot.entry_price =
            Price::try_new(lot.cost_basis.amount() / floored_quantity).unwrap_or(old.entry_price);
    }
    Some(CashInLieu {
        lot_id: lot.lot_id.clone(),
        instrument: lot.instrument.clone(),
        fractional_quantity: Quantity::try_new(fraction).expect("non-negative quantity"),
        basis: cash_basis,
    })
}

/// [`adjust_lot_for_split`] with an explicit fractional-share policy.
pub fn adjust_lot_for_split_with_policy(
    lot: &mut TaxLot,
    ratio_numerator: u64,
    ratio_denominator: u64,
    policy: CorporateActionRounding,
) -> Option<CashInLieu> {
    adjust_lot_for_split(lot, ratio_numerator, ratio_denominator);
    floor_lot_remainder(lot, policy)
}

/// [`adjust_lot_for_bonus`] with an explicit fractional-share policy.
pub fn adjust_lot_for_bonus_with_policy(
    lot: &mut TaxLot,
    ratio_numerator: u64,
    ratio_denominator: u64,
    policy: CorporateActionRounding,
) -> Option<CashInLieu> {
    adjust_lot_for_bonus(lot, ratio_numerator, ratio_denominator);
    floor_lot_remainder(lot, policy)
}

/// Basis allocated to the demerged child: `cost_basis * pct` (pct clamped to
/// `[0, 1]`), rounded half-even to the currency minor unit. Shared by child and
/// parent so the two always sum to the original basis exactly (gap 0021).
fn demerger_allocated_basis(lot: &TaxLot, pct: Decimal) -> Money {
    let pct = pct.clamp(Decimal::ZERO, Decimal::ONE);
    let amount = lot
        .cost_basis
        .amount()
        .checked_mul(pct)
        .unwrap_or(lot.cost_basis.amount());
    Money::new(amount, lot.cost_basis.currency())
        .quantize(rust_decimal::RoundingStrategy::MidpointNearestEven)
}

/// Allocate a new demerged [`TaxLot`] out of an existing lot with a
/// collision-free `{lot_id}:DM:{action_id}` identifier.
///
/// For every `allocation_numerator / allocation_denominator` new shares per
/// held share, a new lot is created for `new_instrument` whose quantity is
/// `lot.quantity * ratio`, remaining quantity `lot.remaining * ratio`, and
/// entry price `lot.entry_price * cost_basis_allocation_pct / ratio`. The
/// child `cost_basis` is exactly `lot.cost_basis * pct` rounded half-even to
/// the minor unit (gap 0021). The original lot's entry price is *not* modified
/// here — the caller reduces it to `entry_price * (1 - pct)` via
/// [`reduce_lot_for_demerger`].
pub fn adjust_lot_for_demerger(
    lot: &TaxLot,
    new_instrument: InstrumentId,
    allocation_numerator: u64,
    allocation_denominator: u64,
    cost_basis_allocation_pct: Decimal,
    action_id: &ActionId,
) -> Option<TaxLot> {
    if allocation_numerator == 0 || allocation_denominator == 0 {
        return None;
    }
    let allocation_ratio =
        Decimal::from(allocation_numerator) / Decimal::from(allocation_denominator);
    let new_quantity = lot.quantity.value() * allocation_ratio;
    if new_quantity <= Decimal::ZERO {
        return None;
    }
    let child_entry = Price::try_new(
        (lot.entry_price.value() * cost_basis_allocation_pct / allocation_ratio).max(Decimal::ZERO),
    )
    .expect("non-negative price");
    let child_quantity = Quantity::try_new(new_quantity).expect("non-negative quantity");
    Some(TaxLot {
        lot_id: tantra_core::LotId::new(format!("{}:DM:{action_id}", lot.lot_id)),
        account_id: lot.account_id.clone(),
        instrument: new_instrument,
        side: lot.side,
        entry_price: child_entry,
        quantity: child_quantity,
        remaining_quantity: Quantity::try_new(lot.remaining_quantity.value() * allocation_ratio)
            .expect("non-negative quantity"),
        entry_date: lot.entry_date,
        created_at: lot.created_at,
        cost_basis: demerger_allocated_basis(lot, cost_basis_allocation_pct),
    })
}

/// Result of [`adjust_lot_for_demerger_with_policy`].
#[derive(Debug, Clone, PartialEq)]
pub struct DemergerAllocation {
    /// New-instrument lot of whole shares; `None` when the entitlement rounds
    /// down to zero shares (or the ratio is invalid).
    pub lot: Option<TaxLot>,
    /// Fractional entitlement (new instrument) to be liquidated as cash.
    pub cash_in_lieu: Option<CashInLieu>,
}

/// [`adjust_lot_for_demerger`] with an explicit fractional-entitlement policy.
///
/// `Exact` returns the legacy lot unchanged with no cash event. With
/// `FloorWholeShares` the new-instrument lot is floored to whole shares; the
/// fraction becomes a [`CashInLieu`] on the new instrument whose `basis` is the
/// basis attributable to the fraction, so retained basis plus cash basis equals
/// the unrounded allocated basis. Sub-one-share entitlements yield no lot and
/// the whole allocation becomes cash in lieu.
pub fn adjust_lot_for_demerger_with_policy(
    lot: &TaxLot,
    new_instrument: InstrumentId,
    allocation_numerator: u64,
    allocation_denominator: u64,
    cost_basis_allocation_pct: Decimal,
    action_id: &ActionId,
    policy: CorporateActionRounding,
) -> DemergerAllocation {
    let Some(mut new_lot) = adjust_lot_for_demerger(
        lot,
        new_instrument,
        allocation_numerator,
        allocation_denominator,
        cost_basis_allocation_pct,
        action_id,
    ) else {
        return DemergerAllocation {
            lot: None,
            cash_in_lieu: None,
        };
    };
    if policy != CorporateActionRounding::Exact {
        // Multiply-before-divide so e.g. 9 * 1/3 is exactly 3, not
        // 2.999...97: repeating-decimal dust must not mint a fake fraction.
        let (num, den) = (
            Decimal::from(allocation_numerator),
            Decimal::from(allocation_denominator),
        );
        new_lot.quantity =
            Quantity::try_new(lot.quantity.value() * num / den).expect("non-negative quantity");
        new_lot.remaining_quantity = Quantity::try_new(lot.remaining_quantity.value() * num / den)
            .expect("non-negative quantity");
    }
    let cash_in_lieu = floor_lot_remainder(&mut new_lot, policy);
    let keep = !new_lot.remaining_quantity.value().is_zero();
    DemergerAllocation {
        lot: keep.then_some(new_lot),
        cash_in_lieu,
    }
}

/// Reduce an existing lot's cost basis after a demerger: the lot keeps
/// `(1 - cost_basis_allocation_pct)` of its original per-share basis. Quantity
/// is untouched (the original scrip keeps all its shares); per-lot counterpart
/// of the aggregate `adjust_for_demerger`'s basis reduction.
pub fn reduce_lot_for_demerger(lot: &mut TaxLot, cost_basis_allocation_pct: Decimal) {
    let remaining_basis = lot.entry_price.value() * (Decimal::ONE - cost_basis_allocation_pct);
    lot.entry_price =
        Price::try_new(remaining_basis.max(Decimal::ZERO)).expect("non-negative price");
    // Gap 0021: parent basis is the exact complement of the child's
    // allocation, so parent + child == original basis with no rounding drift.
    let allocated = demerger_allocated_basis(lot, cost_basis_allocation_pct);
    if let Ok(rest) = lot.cost_basis.checked_sub(allocated) {
        lot.cost_basis = rest;
    }
}

/// Apply a corporate action to a position when `pos.instrument` matches and
/// `pos.entry_date < action.ex_date()`.
/// Returns dividend income if applicable, and new position for demerger.
pub fn apply_corporate_action(
    pos: &mut HeldPosition,
    action: &CorporateAction,
) -> (Money, Option<HeldPosition>) {
    if pos.instrument != *action.instrument() || pos.entry_date >= action.ex_date() {
        return (Money::inr(Decimal::ZERO), None);
    }

    match action {
        CorporateAction::Split {
            ratio_numerator,
            ratio_denominator,
            ..
        } => {
            adjust_for_split(pos, *ratio_numerator, *ratio_denominator);
            (Money::inr(Decimal::ZERO), None)
        }
        CorporateAction::Bonus {
            ratio_numerator,
            ratio_denominator,
            ..
        } => {
            adjust_for_bonus(pos, *ratio_numerator, *ratio_denominator);
            (Money::inr(Decimal::ZERO), None)
        }
        CorporateAction::Dividend {
            amount_per_share, ..
        } => {
            let income = record_dividend(pos, *amount_per_share);
            (income, None)
        }
        // Allotments are applied to lots per account
        // (`AccountState::apply_allotment`); aggregate positions are unchanged.
        CorporateAction::Allotment { .. } => (Money::inr(Decimal::ZERO), None),
        CorporateAction::Demerger {
            new_instrument,
            allocation_numerator,
            allocation_denominator,
            cost_basis_allocation_pct,
            ..
        } => {
            let action_id = action.action_id();
            let new_pos = adjust_for_demerger(
                pos,
                new_instrument.clone(),
                *allocation_numerator,
                *allocation_denominator,
                *cost_basis_allocation_pct,
                &action_id,
            );
            // Update original position's entry price for remaining cost basis
            // This is a simplified adjustment
            let remaining_cost_basis =
                pos.entry_price.value() * (Decimal::ONE - *cost_basis_allocation_pct);
            // Adjust original entry price for the reduced cost basis
            // This is approximate; full implementation would track per-lot
            pos.entry_price = Price::try_new(remaining_cost_basis.max(Decimal::ZERO))
                .expect("non-negative price");
            (Money::inr(Decimal::ZERO), new_pos)
        }
    }
}

/// Apply all eligible corporate actions (`ex_date <= as_of`, matching
/// instrument, and `pos.entry_date < ex_date`) to a position in
/// chronological order, deduplicating within the batch by [`ActionId`].
pub fn apply_corporate_actions_to_position(
    pos: &mut HeldPosition,
    actions: &[CorporateAction],
    as_of: NaiveDate,
) -> Money {
    let mut ordered: Vec<&CorporateAction> = actions
        .iter()
        .filter(|a| {
            a.ex_date() <= as_of
                && pos.instrument == *a.instrument()
                && pos.entry_date < a.ex_date()
        })
        .collect();
    ordered.sort_by_key(|a| a.ex_date());

    let mut seen = BTreeSet::new();
    let mut total_dividend_income = Money::inr(Decimal::ZERO);

    for action in ordered {
        let action_id = action.action_id();
        if !seen.insert(action_id) {
            continue;
        }
        let (dividend, _) = apply_corporate_action(pos, action);
        if dividend.currency() == total_dividend_income.currency() {
            total_dividend_income = Money::inr(total_dividend_income.amount() + dividend.amount());
        }
    }

    total_dividend_income
}

/// Apply corporate actions to all eligible positions in an account
/// idempotently (tracked via `account.applied_corporate_actions`).
pub fn apply_corporate_actions_to_account(
    account: &mut AccountState,
    actions: &[CorporateAction],
    as_of: NaiveDate,
) -> Money {
    let mut ordered: Vec<&CorporateAction> =
        actions.iter().filter(|a| a.ex_date() <= as_of).collect();
    ordered.sort_by_key(|a| a.ex_date());

    let mut total_dividend_income = Money::new(Decimal::ZERO, account.cash.currency());

    for action in ordered {
        let action_id = action.action_id();
        if account.applied_corporate_actions.contains(&action_id) {
            continue;
        }
        if let CorporateAction::Dividend {
            amount_per_share, ..
        } = action
            && amount_per_share.currency() != account.cash.currency()
        {
            continue;
        }
        let target_instrument = action.instrument();
        let ex_date = action.ex_date();
        let mut spawned_positions = Vec::new();
        for pos in &mut account.positions {
            if pos.instrument != *target_instrument || pos.entry_date >= ex_date {
                continue;
            }
            let (dividend, new_pos) = apply_corporate_action(pos, action);
            if dividend.currency() == total_dividend_income.currency() {
                total_dividend_income = Money::new(
                    total_dividend_income.amount() + dividend.amount(),
                    total_dividend_income.currency(),
                );
            }
            if let Some(np) = new_pos {
                spawned_positions.push(np);
            }
        }
        account.positions.extend(spawned_positions);
        account.applied_corporate_actions.insert(action_id);
    }

    total_dividend_income
}

/// State of a multi-account portfolio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioState {
    pub accounts: BTreeMap<String, AccountState>,
    pub base_currency: Currency,
}

impl PortfolioState {
    pub fn new(base_currency: Currency) -> Self {
        Self {
            accounts: BTreeMap::new(),
            base_currency,
        }
    }
}

/// Errors from [`AccountState::apply_order_fill`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccountFillError {
    /// The fee currency differs from the account cash currency.
    #[error("currency mismatch: account cash is {cash}, fee is {fee}")]
    CurrencyMismatch { cash: String, fee: String },
    /// A derived price or quantity violated a value-object invariant.
    #[error("invalid fill arithmetic: {0}")]
    InvalidValue(String),
}

/// Per-account aggregate state: cash, held positions, the canonical FIFO
/// tax-lot book, and the set of applied corporate actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountState {
    pub cash: Money,
    pub positions: Vec<HeldPosition>,
    /// Canonical FIFO tax lots backing the positions.
    pub lots: Vec<TaxLot>,
    /// Applied corporate action digests for strict idempotency on replay.
    pub applied_corporate_actions: BTreeSet<ActionId>,
    /// Optional per-lot product/holding-threshold classification (gap 0020
    /// slice B). Lots without an entry are treated as delivery equity with
    /// the default 365-day threshold. Absent in older serialized state.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lot_classifications: BTreeMap<tantra_core::LotId, tantra_core::LotClassification>,
}

impl AccountState {
    pub fn new(currency: Currency, positions: Vec<HeldPosition>) -> Self {
        Self {
            cash: Money::new(Decimal::ZERO, currency),
            positions,
            lots: Vec::new(),
            applied_corporate_actions: BTreeSet::new(),
            lot_classifications: BTreeMap::new(),
        }
    }

    /// Attach (or replace) the classification of a lot, keyed by its lot id.
    pub fn set_lot_classification(&mut self, c: tantra_core::LotClassification) {
        self.lot_classifications.insert(c.lot_id.clone(), c);
    }

    /// Classification of lot `id`, if one was set.
    pub fn lot_classification(
        &self,
        id: &tantra_core::LotId,
    ) -> Option<&tantra_core::LotClassification> {
        self.lot_classifications.get(id)
    }

    /// Drop lots whose `remaining_quantity` is zero and return how many were
    /// removed (gap 0022 item 3).
    ///
    /// Exhausted lots are skipped by [`AccountState::match_lots`] and add
    /// nothing to positions, so realized PnL, positions and every later
    /// match result are unchanged. Persist or project lot history *before*
    /// compacting if closed-lot reporting is needed.
    pub fn compact_exhausted_lots(&mut self) -> usize {
        let before = self.lots.len();
        self.lots.retain(|lot| !lot.is_exhausted());
        let live: BTreeSet<&tantra_core::LotId> = self.lots.iter().map(|l| &l.lot_id).collect();
        self.lot_classifications.retain(|id, _| live.contains(id));
        before - self.lots.len()
    }

    /// Signed net quantity held in `instrument`: Long = +qty, Short = -qty,
    /// absent = 0.
    pub fn net_quantity(&self, instrument: &InstrumentId) -> Decimal {
        self.positions
            .iter()
            .find(|p| &p.instrument == instrument)
            .map_or(Decimal::ZERO, |p| match p.side {
                PositionSide::Long => p.quantity.value(),
                PositionSide::Short => -p.quantity.value(),
            })
    }

    /// Apply one order fill to cash and to the position-level book, with
    /// signed-net-quantity semantics. Returns the realized PnL of this fill
    /// (fees are cash-only, never part of PnL).
    ///
    /// Buy: `cash -= qty*price + fee`; Sell: `cash += qty*price - fee` (cash
    /// may go negative; no balance check). Same-direction fills re-average the
    /// entry price; opposite fills realize PnL on the closed quantity, and any
    /// excess flips the position at the fill price. A fully closed position is
    /// kept with zero quantity. `timestamp` is injected by the caller.
    ///
    /// Position-level only: no [`TaxLot`]s are created or consumed; lot
    /// tracking via [`AccountState::record_lot`] / [`AccountState::match_lots`]
    /// remains the caller's choice. On error the state is left untouched.
    pub fn apply_order_fill(
        &mut self,
        instrument: &InstrumentId,
        side: OrderSide,
        quantity: Quantity,
        price: Price,
        fee: Money,
        timestamp: DateTime<Utc>,
    ) -> Result<Money, AccountFillError> {
        if fee.currency() != self.cash.currency() {
            return Err(AccountFillError::CurrencyMismatch {
                cash: format!("{:?}", self.cash.currency()),
                fee: format!("{:?}", fee.currency()),
            });
        }
        let plan = self.plan_position_fill(instrument, side, quantity, price)?;
        let notional = quantity.value() * price.value();
        self.cash = Money::new(
            if matches!(side, OrderSide::Buy) {
                self.cash.amount() - notional - fee.amount()
            } else {
                self.cash.amount() + notional - fee.amount()
            },
            self.cash.currency(),
        );
        Ok(self.commit_position_fill(instrument, plan, timestamp))
    }

    /// Apply one fill to the position-level book only: `cash` is never
    /// touched and no fee is involved. Returns the realized PnL of this fill
    /// in the account currency.
    ///
    /// Semantics match [`AccountState::apply_order_fill`]'s position half:
    /// same-direction fills re-average the entry price, opposite fills realize
    /// PnL on the closed quantity and any excess flips the position at the
    /// fill price; a fully closed position is kept with zero quantity.
    ///
    /// Intended for callers (e.g. the backtester) that run their own cash and
    /// settlement accounting. On error the state is left untouched.
    pub fn apply_position_fill(
        &mut self,
        instrument: &InstrumentId,
        side: OrderSide,
        quantity: Quantity,
        price: Price,
        timestamp: DateTime<Utc>,
    ) -> Result<Money, AccountFillError> {
        let plan = self.plan_position_fill(instrument, side, quantity, price)?;
        Ok(self.commit_position_fill(instrument, plan, timestamp))
    }

    /// Compute (without mutating) the position state after a fill.
    fn plan_position_fill(
        &self,
        instrument: &InstrumentId,
        side: OrderSide,
        quantity: Quantity,
        price: Price,
    ) -> Result<PositionFillPlan, AccountFillError> {
        let invalid = |what: &str| AccountFillError::InvalidValue(what.to_string());
        let q = quantity.value();
        let px = price.value();
        let fill_side = if matches!(side, OrderSide::Buy) {
            PositionSide::Long
        } else {
            PositionSide::Short
        };
        let idx = self
            .positions
            .iter()
            .position(|p| &p.instrument == instrument);
        let (mut new_side, mut new_qty, mut new_entry, mut pnl) = match idx {
            Some(i) => {
                let p = &self.positions[i];
                (
                    p.side,
                    p.quantity.value(),
                    p.entry_price.value(),
                    Decimal::ZERO,
                )
            }
            None => (fill_side, Decimal::ZERO, px, Decimal::ZERO),
        };
        if new_qty.is_zero() {
            new_side = fill_side;
            new_qty = q;
            new_entry = px;
        } else if new_side == fill_side {
            let total = new_qty + q;
            new_entry = (new_entry * new_qty + px * q) / total;
            new_qty = total;
        } else {
            let closed = new_qty.min(q);
            pnl = match new_side {
                PositionSide::Long => (px - new_entry) * closed,
                PositionSide::Short => (new_entry - px) * closed,
            };
            if q > new_qty {
                new_side = fill_side;
                new_qty = q - new_qty;
                new_entry = px;
            } else {
                new_qty -= closed;
            }
        }
        Ok(PositionFillPlan {
            idx,
            side: new_side,
            quantity: Quantity::try_new(new_qty).map_err(|_| invalid("position quantity"))?,
            entry: Price::try_new(new_entry).map_err(|_| invalid("entry price"))?,
            pnl,
        })
    }

    /// Apply a validated [`PositionFillPlan`]; infallible.
    fn commit_position_fill(
        &mut self,
        instrument: &InstrumentId,
        plan: PositionFillPlan,
        timestamp: DateTime<Utc>,
    ) -> Money {
        let currency = self.cash.currency();
        match plan.idx {
            Some(i) => {
                let p = &mut self.positions[i];
                p.side = plan.side;
                p.quantity = plan.quantity;
                p.entry_price = plan.entry;
                p.realized_pnl = Money::new(
                    p.realized_pnl.amount() + plan.pnl,
                    p.realized_pnl.currency(),
                );
                p.updated_at = timestamp;
            }
            None => {
                let mut p = HeldPosition::new(
                    instrument.clone(),
                    plan.side,
                    plan.quantity,
                    plan.entry,
                    timestamp.with_timezone(&ist_offset()).date_naive(),
                )
                .with_updated_at(timestamp);
                p.realized_pnl = Money::new(plan.pnl, currency);
                self.positions.push(p);
            }
        }
        Money::new(plan.pnl, currency)
    }

    /// Record a tax lot into the aggregate: append it to the lot book and
    /// create-or-merge the backing [`HeldPosition`].
    ///
    /// This is the aggregate-level operation the repository layer used to
    /// perform inline; keeping it here lets the in-memory repository, a future
    /// PostgreSQL projection, and tests share one implementation.
    pub fn record_lot(&mut self, lot: &TaxLot) {
        self.lots.push(lot.clone());
        let instrument = lot.instrument.clone();
        match self
            .positions
            .iter_mut()
            .find(|p| p.instrument == instrument)
        {
            Some(pos) => {
                pos.quantity = Quantity::try_new(pos.quantity.value() + lot.quantity.value())
                    .expect("non-negative quantity");
                pos.updated_at = lot.created_at;
            }
            None => {
                self.positions.push(
                    HeldPosition::new(
                        instrument,
                        lot.side,
                        lot.quantity,
                        lot.entry_price,
                        lot.entry_date,
                    )
                    .with_updated_at(lot.created_at),
                );
            }
        }
    }

    /// Apply every applicable corporate action (`ex_date <= as_of`, matching
    /// `lot.instrument`, and `lot.entry_date < ex_date`) directly onto the
    /// FIFO [`TaxLot`] book, keeping [`HeldPosition`]s as a projection over
    /// the adjusted lots. Each applied action is recorded in
    /// [`AccountState::applied_corporate_actions`] so replaying actions across
    /// ticks or restarts is a strict no-op. Returns total dividend income
    /// accrued in account currency.
    pub fn apply_corporate_actions_to_lots(
        &mut self,
        actions: &[CorporateAction],
        as_of: NaiveDate,
    ) -> Money {
        let mut ordered: Vec<&CorporateAction> =
            actions.iter().filter(|a| a.ex_date() <= as_of).collect();
        ordered.sort_by_key(|a| a.ex_date());

        let mut total_dividend = Money::new(Decimal::ZERO, self.cash.currency());
        for action in ordered {
            let action_id = action.action_id();
            if self.applied_corporate_actions.contains(&action_id) {
                continue;
            }
            match action {
                // Applied per account by `apply_allotment`; never marked here.
                CorporateAction::Allotment { .. } => continue,
                CorporateAction::Split {
                    instrument,
                    ratio_numerator,
                    ratio_denominator,
                    ex_date,
                } => {
                    for lot in &mut self.lots {
                        if lot.instrument != *instrument || lot.entry_date >= *ex_date {
                            continue;
                        }
                        adjust_lot_for_split(lot, *ratio_numerator, *ratio_denominator);
                    }
                }
                CorporateAction::Bonus {
                    instrument,
                    ratio_numerator,
                    ratio_denominator,
                    ex_date,
                } => {
                    for lot in &mut self.lots {
                        if lot.instrument != *instrument || lot.entry_date >= *ex_date {
                            continue;
                        }
                        adjust_lot_for_bonus(lot, *ratio_numerator, *ratio_denominator);
                    }
                }
                CorporateAction::Dividend {
                    instrument,
                    amount_per_share,
                    ex_date,
                    ..
                } => {
                    if amount_per_share.currency() != self.cash.currency() {
                        continue;
                    }
                    let per_share = amount_per_share.amount().max(Decimal::ZERO);
                    for lot in &self.lots {
                        if lot.instrument != *instrument || lot.entry_date >= *ex_date {
                            continue;
                        }
                        let income = per_share * lot.remaining_quantity.value();
                        total_dividend =
                            Money::new(total_dividend.amount() + income, total_dividend.currency());
                    }
                }
                CorporateAction::Demerger {
                    instrument,
                    new_instrument,
                    allocation_numerator,
                    allocation_denominator,
                    cost_basis_allocation_pct,
                    ex_date,
                } => {
                    let mut new_lots = Vec::new();
                    for lot in &mut self.lots {
                        if lot.instrument != *instrument
                            || lot.entry_date >= *ex_date
                            || lot.is_exhausted()
                        {
                            continue;
                        }
                        if let Some(new_lot) = adjust_lot_for_demerger(
                            lot,
                            new_instrument.clone(),
                            *allocation_numerator,
                            *allocation_denominator,
                            *cost_basis_allocation_pct,
                            &action_id,
                        ) {
                            new_lots.push(new_lot);
                        }
                        reduce_lot_for_demerger(lot, *cost_basis_allocation_pct);
                    }
                    self.lots.extend(new_lots);
                }
            }
            self.applied_corporate_actions.insert(action_id);
        }
        self.rebuild_positions_from_lots();
        total_dividend
    }

    /// Apply a free [`CorporateAction::Allotment`] to this account: opens a
    /// zero-cost long lot dated at the ex-date. The caller picks the account
    /// (this state does not know its own id). Returns `false` with no change
    /// unless `action` is an allotment with `ex_date <= as_of` not yet applied.
    pub fn apply_allotment(&mut self, action: &CorporateAction, as_of: NaiveDate) -> bool {
        let CorporateAction::Allotment {
            account,
            instrument,
            quantity,
            ex_date,
        } = action
        else {
            return false;
        };
        if *ex_date > as_of {
            return false;
        }
        let action_id = action.action_id();
        if self.applied_corporate_actions.contains(&action_id) {
            return false;
        }
        let currency = instrument.exchange().currency();
        self.lots.push(TaxLot {
            lot_id: format!("allot:{action_id}").into(),
            account_id: account.clone(),
            instrument: instrument.clone(),
            side: PositionSide::Long,
            entry_price: Price::ZERO,
            quantity: *quantity,
            cost_basis: Money::zero(currency),
            remaining_quantity: *quantity,
            entry_date: *ex_date,
            created_at: ex_date
                .and_hms_opt(0, 0, 0)
                .map_or(DateTime::<Utc>::UNIX_EPOCH, |t| t.and_utc()),
        });
        self.applied_corporate_actions.insert(action_id);
        self.rebuild_positions_from_lots();
        true
    }

    /// Rebuild the aggregate [`HeldPosition`]s as a projection over the
    /// [`TaxLot`] book (gap 0029).
    ///
    /// Lots of one instrument may be open on both sides (a delivery long and
    /// an intraday short under product-aware matching), so the position is the
    /// net: long remaining quantity minus short remaining quantity. Its side is
    /// the side of the net, its entry price the remaining-quantity-weighted
    /// average of the open lots on that side, and its entry date the earliest
    /// open lot on that side (the earliest lot of any side when nothing is
    /// open). A flat net keeps the position's side with quantity and entry
    /// price zero. An existing position keeps its entry date unless the net
    /// flips its side. Positions for instruments that have lots but no position
    /// yet are created; positions whose instrument has no lots are left as-is
    /// (realized PnL and update stamps are preserved).
    fn rebuild_positions_from_lots(&mut self) {
        /// Open quantity, weighted basis and earliest open entry date of one side.
        #[derive(Default)]
        struct SideGroup {
            qty: Decimal,
            basis: Decimal,
            earliest_open: Option<NaiveDate>,
        }
        struct LotGroup {
            long: SideGroup,
            short: SideGroup,
            earliest_any: NaiveDate,
        }
        let mut grouped: BTreeMap<InstrumentId, LotGroup> = BTreeMap::new();
        for lot in &self.lots {
            let remaining = lot.remaining_quantity.value().max(Decimal::ZERO);
            let entry = grouped
                .entry(lot.instrument.clone())
                .or_insert_with(|| LotGroup {
                    long: SideGroup::default(),
                    short: SideGroup::default(),
                    earliest_any: lot.entry_date,
                });
            entry.earliest_any = entry.earliest_any.min(lot.entry_date);
            let side = match lot.side {
                PositionSide::Long => &mut entry.long,
                PositionSide::Short => &mut entry.short,
            };
            side.qty += remaining;
            side.basis += remaining * lot.entry_price.value();
            if remaining > Decimal::ZERO {
                side.earliest_open = Some(
                    side.earliest_open
                        .map_or(lot.entry_date, |d| d.min(lot.entry_date)),
                );
            }
        }
        let latest_stamp = self
            .lots
            .iter()
            .map(|lot| lot.created_at)
            .max()
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
        for (instrument, group) in grouped {
            let net = group.long.qty - group.short.qty;
            let (net_side, side_group) = if net > Decimal::ZERO {
                (Some(PositionSide::Long), Some(&group.long))
            } else if net < Decimal::ZERO {
                (Some(PositionSide::Short), Some(&group.short))
            } else {
                (None, None)
            };
            let quantity = Quantity::try_new(net.abs()).expect("non-negative quantity");
            let entry_price = match side_group {
                Some(g) if g.qty > Decimal::ZERO => {
                    Price::try_new(g.basis / g.qty).expect("non-negative price")
                }
                _ => Price::ZERO,
            };
            let entry_date = side_group
                .and_then(|g| g.earliest_open)
                .unwrap_or(group.earliest_any);
            if let Some(pos) = self
                .positions
                .iter_mut()
                .find(|p| p.instrument == instrument)
            {
                if let Some(side) = net_side
                    && side != pos.side
                {
                    // A flip opens a position on the other side: date it from that side's lots.
                    pos.side = side;
                    pos.entry_date = entry_date;
                }
                pos.quantity = quantity;
                pos.entry_price = entry_price;
            } else {
                self.positions.push(
                    HeldPosition::new(
                        instrument,
                        net_side.unwrap_or(PositionSide::Long),
                        quantity,
                        entry_price,
                        entry_date,
                    )
                    .with_updated_at(latest_stamp),
                );
            }
        }
    }

    /// Match an incoming fill against open tax lots using strict FIFO
    /// matching, roll the realized PnL onto the matching [`HeldPosition`],
    /// and return the per-lot matching details.
    ///
    /// Thin wrapper over [`AccountState::match_lots_with_remainder`] that
    /// drops the unmatched remainder. Holding periods are computed against
    /// the fill's IST calendar date (see [`IST_OFFSET_SECS`]), not UTC.
    pub fn match_lots(&mut self, fill: &LotFill) -> Vec<MatchedLot> {
        self.match_lots_with_remainder(fill).matched
    }

    /// FIFO-match a fill and also report the unmatched remainder.
    ///
    /// Only opposing sides match: a `Sell` fill closes `Long` lots and a `Buy`
    /// fill closes `Short` lots (Indian equity delivery semantics). Matched
    /// quantity never exceeds the fill; `unmatched_quantity` is the part of
    /// the fill that closed nothing (a fresh opening or flip leg). The holding
    /// period uses the IST calendar date of `fill.timestamp` so it is
    /// consistent with the exchange-local `entry_date` of lots (gap 0020).
    pub fn match_lots_with_remainder(&mut self, fill: &LotFill) -> LotMatch {
        self.match_lots_filtered(fill, None)
    }

    /// Product-aware FIFO match (gap 0020 slice B): only lots whose effective
    /// product equals `product` are eligible. The effective product is the
    /// lot's [`tantra_core::LotClassification::product`], or
    /// [`Product::Delivery`] when the lot is unclassified. Whatever cannot be
    /// matched is reported in `unmatched_quantity`.
    pub fn match_lots_for_product(&mut self, fill: &LotFill, product: Product) -> LotMatch {
        self.match_lots_filtered(fill, Some(product))
    }

    fn match_lots_filtered(&mut self, fill: &LotFill, product_filter: Option<Product>) -> LotMatch {
        let mut matched_lots = Vec::new();
        let mut remaining_fill = fill.quantity.value();
        let fill_date = fill.timestamp.with_timezone(&ist_offset()).date_naive();

        let classifications = &self.lot_classifications;
        for lot in self.lots.iter_mut() {
            if lot.instrument != fill.instrument || lot.is_exhausted() {
                continue;
            }
            let classification = classifications.get(&lot.lot_id);
            if let Some(want) = product_filter {
                let effective = classification.map_or(Product::Delivery, |c| c.product);
                if effective != want {
                    continue;
                }
            }

            // Only match against opposing side (Long vs Sell, Short vs Buy)
            let is_closing = matches!(
                (lot.side, fill.side),
                (PositionSide::Long, OrderSide::Sell) | (PositionSide::Short, OrderSide::Buy)
            );
            if !is_closing {
                continue;
            }

            let lot_avail = lot.remaining_quantity.value();
            let match_qty_dec = remaining_fill.min(lot_avail);
            if match_qty_dec <= Decimal::ZERO {
                continue;
            }

            let entry_p = lot.entry_price.value();
            let exit_p = fill.price.value();
            let pnl_unit = match lot.side {
                PositionSide::Long => exit_p - entry_p,
                PositionSide::Short => entry_p - exit_p,
            };
            let realized_pnl = Money::inr(pnl_unit * match_qty_dec);

            let holding_days = (fill_date - lot.entry_date).num_days();
            let is_long_term = match classification {
                Some(c) => c.is_long_term(holding_days),
                None => holding_days > 365,
            };

            matched_lots.push(MatchedLot {
                lot_id: lot.lot_id.clone(),
                matched_quantity: Quantity::try_new(match_qty_dec).expect("non-negative quantity"),
                entry_price: lot.entry_price,
                exit_price: fill.price,
                realized_pnl,
                holding_period_days: holding_days,
                is_long_term,
            });

            lot.remaining_quantity =
                Quantity::try_new(lot_avail - match_qty_dec).expect("non-negative quantity");
            remaining_fill -= match_qty_dec;

            if remaining_fill <= Decimal::ZERO {
                break;
            }
        }

        // Roll the aggregate's realized PnL and quantity onto the position.
        let total_matched: Decimal = matched_lots
            .iter()
            .map(|m| m.matched_quantity.value())
            .sum();
        if total_matched > Decimal::ZERO {
            let total_realized: Decimal =
                matched_lots.iter().map(|m| m.realized_pnl.amount()).sum();
            if let Some(pos) = self
                .positions
                .iter_mut()
                .find(|p| p.instrument == fill.instrument)
            {
                pos.quantity =
                    Quantity::try_new((pos.quantity.value() - total_matched).max(Decimal::ZERO))
                        .expect("non-negative quantity");
                pos.realized_pnl = Money::inr(pos.realized_pnl.amount() + total_realized);
                pos.updated_at = fill.timestamp;
            }
        }

        let unmatched = (fill.quantity.value() - total_matched).max(Decimal::ZERO);
        LotMatch {
            matched: matched_lots,
            unmatched_quantity: Quantity::try_new(unmatched).expect("non-negative quantity"),
        }
    }
}

/// Market marks (last price) for instruments.
#[derive(Debug, Clone)]
pub struct Marks {
    pub marks: HashMap<InstrumentId, Price>,
}

impl Default for Marks {
    fn default() -> Self {
        Self::new()
    }
}

impl Marks {
    pub fn new() -> Self {
        Self {
            marks: HashMap::new(),
        }
    }

    pub fn with(mut self, instrument: InstrumentId, price: Price) -> Self {
        self.marks.insert(instrument, price);
        self
    }
}

/// Portfolio valuation result.
#[derive(Debug, Clone)]
pub struct PortfolioSnapshot {
    pub totals: Money,
    pub breakdown: BTreeMap<String, Money>,
    pub unrealized_pnl: Money,
    pub realized_pnl: Money,
}

/// Compute the portfolio valuation given state and market marks.
///
/// Pure and deterministic: no clock, no I/O, byte-identical output for equal
/// inputs. Realized PnL comes from every held position (a flat position's
/// realized PnL still counts); market value and unrealized PnL come only from
/// open positions against their marks (unmarked positions value at zero).
pub fn value(state: &PortfolioState, marks: &Marks) -> PortfolioSnapshot {
    let mut totals = Money::inr(Decimal::ZERO);
    let mut total_unrealized = Money::inr(Decimal::ZERO);
    let mut total_realized = Money::inr(Decimal::ZERO);
    let mut breakdown: BTreeMap<String, Money> = BTreeMap::new();

    for account in state.accounts.values() {
        for pos in &account.positions {
            let market_price = marks
                .marks
                .get(&pos.instrument)
                .copied()
                .unwrap_or(Price::ZERO);
            let market_value = Money::inr(market_price.value() * pos.quantity.value());
            let cost_basis = Money::inr(pos.entry_price.value() * pos.quantity.value());

            totals = Money::inr(totals.amount() + market_value.amount());
            total_unrealized =
                Money::inr(total_unrealized.amount() + market_value.amount() - cost_basis.amount());
            total_realized = Money::inr(total_realized.amount() + pos.realized_pnl.amount());

            *breakdown
                .entry(pos.instrument.symbol().to_string())
                .or_insert(Money::inr(Decimal::ZERO)) = market_value;
        }
    }

    PortfolioSnapshot {
        totals,
        breakdown,
        unrealized_pnl: total_unrealized,
        realized_pnl: total_realized,
    }
}

/// FIFO-consistency booking for bracket-order exit legs (gap 0012 follow-on,
/// plan 0005 T12.7): replay a bracket's `PartialExit` + `StopTriggered` exits
/// through [`AccountState::apply_position_fill`] so the account's realized P&L is booked
/// against its FIFO cost basis instead of the bracket's single-anchored
/// `(exit − entry) × qty` audit P&L. When the account already holds earlier
/// lots in the same instrument, the two can differ — the FIFO booking
/// realises the earlier lots' price advantage first.
///
/// `exits` are the bracket's exit legs in fill order as `(price, qty)` tuples
/// (see `crate::oms::BracketOrder::fifo_exits`; the OMS crate feeds
/// this engine, never the other way around — portfolio is L1 and must not
/// depend on oms). `side` is the bracket's entry-side position (`Long` for a
/// buy bracket), so every exit is a closing fill against that side (`Sell` for
/// `Long`, `Buy` for `Short`). Each exit is routed through
/// [`AccountState::apply_position_fill`], which realises P&L against the
/// account's current cost basis; the total realized P&L is returned as exact
/// `Decimal` `Money`.
///
/// Short-flip guard: an exit quantity is clamped to the account's currently
/// available position in `instrument` on `side`, so a malformed or
/// out-of-order exit stream can never drive the FIFO position negative or
/// reverse it (the `BracketOrder` aggregate enforces the same invariant
/// upstream via its own `QuantityMismatch` guard). Non-positive exits are
/// no-ops; on an account with no position in the instrument the function is a
/// safe no-op returning zero.
pub fn apply_bracket_exits(
    account: &mut AccountState,
    instrument: &InstrumentId,
    side: PositionSide,
    exits: &[(Price, Quantity)],
) -> Money {
    let exit_side = match side {
        PositionSide::Long => OrderSide::Sell,
        PositionSide::Short => OrderSide::Buy,
    };
    let mut total = Money::inr(Decimal::ZERO);
    for (price, qty) in exits {
        if qty.value() <= Decimal::ZERO {
            continue;
        }
        let available = account
            .positions
            .iter()
            .find(|p| p.instrument == *instrument && p.side == side)
            .map_or(Decimal::ZERO, |p| p.quantity.value());
        let clamped = qty.value().min(available);
        if clamped <= Decimal::ZERO {
            continue;
        }
        let Some(updated_at) = account
            .positions
            .iter()
            .find(|p| p.instrument == *instrument && p.side == side)
            .map(|p| p.updated_at)
        else {
            continue;
        };
        // The position's own `updated_at` is re-used so no clock is read here.
        let Ok(fill_qty) = Quantity::try_new(clamped) else {
            continue;
        };
        let Ok(realized) =
            account.apply_position_fill(instrument, exit_side, fill_qty, *price, updated_at)
        else {
            continue;
        };
        total = Money::inr(total.amount() + realized.amount());
    }
    total
}

/// Build a `HeldPosition` from a fill event, initializing entry price and FIFO lot tracking.
pub fn init_position(
    instrument_id: InstrumentId,
    side: PositionSide,
    qty: u64,
    price: Price,
    entry_date: NaiveDate,
) -> HeldPosition {
    HeldPosition::new(
        instrument_id,
        side,
        Quantity::from_u64(qty),
        price,
        entry_date,
    )
}

/// A trade execution record with trade and settlement dates.
/// T+1 settlement: trades settle one business day after the trade date.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trade {
    pub trade_date: NaiveDate,
    /// Settlement date (trade_date + 1 business day)
    pub settle_date: NaiveDate,
    pub instrument: InstrumentId,
    pub side: PositionSide,
    pub quantity: u64,
    pub price: Price,
    /// Minor units (paise) for cash flow
    pub cash_flow: i64,
}

/// Settlement result for a T+1 settlement operation (trade-based settlement).
#[derive(Debug, Clone)]
pub struct TradeSettlementResult {
    /// Accounts affected by the settlement
    pub affected_accounts: Vec<String>,
    /// Cash moved between accounts (positive = net cash inflow to account)
    pub cash_movements: BTreeMap<String, Money>,
    /// Positions changed (securities moved)
    pub position_changes: BTreeMap<String, i64>, // net quantity change per instrument (positive = long increase)
    /// Whether settlement was successful
    pub successful: bool,
    /// Error message if settlement failed
    pub error: Option<String>,
}

/// Perform T+1 settlement on all trades that have reached their settle_date.
/// Moves cash and securities between accounts to reflect settled trades.
pub fn settle_trades(
    state: &mut PortfolioState,
    trades: &[Trade],
    current_date: NaiveDate,
) -> TradeSettlementResult {
    let mut affected_accounts: Vec<String> = Vec::new();
    let mut cash_movements: BTreeMap<String, Money> = BTreeMap::new();
    let mut position_changes: BTreeMap<String, i64> = BTreeMap::new();
    let successful = true;
    let error: Option<String> = None;

    for trade in trades {
        // Check if this trade's settle_date has arrived
        if trade.settle_date <= current_date {
            // Find the account(s) that have positions in this instrument
            for (account_name, account) in &mut state.accounts {
                affected_accounts.push(account_name.clone());

                // If account has a position in this instrument, adjust it
                let pos_idx = account
                    .positions
                    .iter()
                    .position(|p| p.instrument == trade.instrument);

                if let Some(idx) = pos_idx {
                    if trade.side == PositionSide::Long {
                        // Reduce long position (someone is selling to this account's buyer)
                        *position_changes
                            .entry(trade.instrument.symbol().to_string())
                            .or_insert(0) -= i64::try_from(trade.quantity).unwrap_or(i64::MAX);

                        // Adjust cash: add proceeds
                        let proceeds =
                            Money::inr(trade.price.value() * Decimal::from(trade.quantity));
                        let cash_entry = cash_movements
                            .entry(account_name.clone())
                            .or_insert_with(|| Money::inr(Decimal::ZERO));
                        *cash_entry = Money::inr(cash_entry.amount() + proceeds.amount());

                        // Reduce position quantity
                        if let Some(p) = account.positions.get_mut(idx) {
                            p.quantity = Quantity::try_new(
                                (p.quantity.value() - Decimal::from(trade.quantity))
                                    .max(Decimal::ZERO),
                            )
                            .expect("non-negative quantity");
                        }
                    } else if trade.side == PositionSide::Short {
                        // Cover short position
                        *position_changes
                            .entry(trade.instrument.symbol().to_string())
                            .or_insert(0) += i64::try_from(trade.quantity).unwrap_or(i64::MAX);

                        // Adjust cash: subtract buy-in cost
                        let cost = Money::inr(trade.price.value() * Decimal::from(trade.quantity));
                        let cash_entry = cash_movements
                            .entry(account_name.clone())
                            .or_insert_with(|| Money::inr(Decimal::ZERO));
                        *cash_entry = Money::inr(cash_entry.amount() - cost.amount());

                        // Remove or reduce short position
                        if let Some(p) = account.positions.get_mut(idx) {
                            p.quantity = Quantity::try_new(
                                (p.quantity.value() - Decimal::from(trade.quantity))
                                    .max(Decimal::ZERO),
                            )
                            .expect("non-negative quantity");
                            if p.quantity.value() <= Decimal::ZERO {
                                account.positions.remove(idx);
                            }
                        }
                    }
                } else {
                    // No existing position - this is a new trade settlement
                    // Cash flow for buying/selling
                    if trade.side == PositionSide::Long {
                        // Buyer pays cash
                        let cost = Money::inr(trade.price.value() * Decimal::from(trade.quantity));
                        let cash_entry = cash_movements
                            .entry(account_name.clone())
                            .or_insert_with(|| Money::inr(Decimal::ZERO));
                        *cash_entry = Money::inr(cash_entry.amount() - cost.amount());
                    } else {
                        // Seller receives cash
                        let proceeds =
                            Money::inr(trade.price.value() * Decimal::from(trade.quantity));
                        let cash_entry = cash_movements
                            .entry(account_name.clone())
                            .or_insert_with(|| Money::inr(Decimal::ZERO));
                        *cash_entry = Money::inr(cash_entry.amount() + proceeds.amount());
                    }

                    // Create position if buying
                    if trade.side == PositionSide::Long {
                        account.positions.push(HeldPosition::new(
                            trade.instrument.clone(),
                            PositionSide::Long,
                            Quantity::from_u64(trade.quantity),
                            trade.price,
                            trade.trade_date,
                        ));
                    }
                }
            }
        }
    }

    TradeSettlementResult {
        affected_accounts,
        cash_movements,
        position_changes,
        successful,
        error,
    }
}

/// Capital gains computation for a single lot.
/// Uses FIFO cost basis method with holding period awareness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapitalGainType {
    ShortTerm, // Held <= 365 days
    LongTerm,  // Held > 365 days
}

/// Compute capital gains for a sold portion of a position.
/// Uses FIFO: first-in-first-out lot elimination.
/// Returns realized PnL and the capital gain type (short/long term).
pub fn compute_capital_gains(
    pos: &HeldPosition,
    sale_qty: u64,
    sale_price: Price,
    sale_date: NaiveDate,
) -> (Money, CapitalGainType) {
    let sale_qty_dec = Decimal::from(sale_qty);
    let sale_price_dec = sale_price.value();
    let entry_price_dec = pos.entry_price.value();
    let holding_period = sale_date.signed_duration_since(pos.entry_date).num_days();

    let mut capital_gain_type = CapitalGainType::ShortTerm;

    // Determine holding period category
    if holding_period > 365 {
        capital_gain_type = CapitalGainType::LongTerm;
    }

    // Compute PnL: proceeds - cost basis for the sold quantity
    let pnl_amount = (sale_price_dec - entry_price_dec) * sale_qty_dec;
    let realized_pnl = Money::inr(pnl_amount);

    (realized_pnl, capital_gain_type)
}

/// Tax summary for a portfolio period.
#[derive(Debug, Clone)]
pub struct TaxSummary {
    /// Total realized PnL
    pub total_realized_pnl: Money,
    /// Short-term capital gains
    pub short_term_pnl: Money,
    /// Long-term capital gains
    pub long_term_pnl: Money,
    /// Total securities sold (quantity)
    pub total_sold_qty: u64,
    /// Period covered (from to)
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
}

impl TaxSummary {
    /// Build a summary from per-lot match results (gap 0020 slice B).
    ///
    /// Short/long-term PnL are split by `MatchedLot::is_long_term`; the total
    /// is their sum. `total_sold_qty` is the sum of matched quantities
    /// truncated toward zero to `u64` (fractional quantity is dropped).
    pub fn from_matched_lots(
        matched: &[MatchedLot],
        period_start: NaiveDate,
        period_end: NaiveDate,
    ) -> Self {
        let mut short_term = Decimal::ZERO;
        let mut long_term = Decimal::ZERO;
        let mut qty = Decimal::ZERO;
        for m in matched {
            if m.is_long_term {
                long_term += m.realized_pnl.amount();
            } else {
                short_term += m.realized_pnl.amount();
            }
            qty += m.matched_quantity.value();
        }
        let total_sold_qty = u64::try_from(qty.trunc().max(Decimal::ZERO)).unwrap_or(u64::MAX);
        TaxSummary {
            total_realized_pnl: Money::inr(short_term + long_term),
            short_term_pnl: Money::inr(short_term),
            long_term_pnl: Money::inr(long_term),
            total_sold_qty,
            period_start,
            period_end,
        }
    }

    /// Generate a tax summary from a series of realized fills.
    /// Uses FIFO cost basis with holding period awareness.
    ///
    /// # Corporate Actions
    /// Corporate actions (splits, bonuses, dividends, demergers) that occurred
    /// before the fill date are applied to positions before computing FIFO cost basis.
    /// This ensures accurate cost basis tracking after corporate actions.
    ///
    /// Position-level average cost; for exact per-lot, product-aware totals
    /// use [`TaxSummary::from_matched_lots`].
    pub fn from_fills(
        fills: &[(
            &AccountState,
            InstrumentId,
            PositionSide,
            u64,
            Price,
            NaiveDate,
        )],
        period_start: NaiveDate,
        period_end: NaiveDate,
        corporate_actions: &[CorporateAction],
    ) -> Self {
        let mut total_realized_pnl = Money::inr(Decimal::ZERO);
        let mut short_term_pnl = Money::inr(Decimal::ZERO);
        let mut long_term_pnl = Money::inr(Decimal::ZERO);
        let mut total_sold_qty: u64 = 0;

        for (account, instrument_id, _side, fill_qty, fill_price, fill_date) in fills {
            let pos_idx = account
                .positions
                .iter()
                .position(|p| p.instrument == *instrument_id);

            if let Some(idx) = pos_idx {
                // Create a mutable copy of the position to apply corporate actions
                let mut pos = account.positions[idx].clone();

                // Apply corporate actions that occurred before this fill date
                // This adjusts the position's quantity and entry_price for accurate FIFO cost basis
                let _dividend_income =
                    apply_corporate_actions_to_position(&mut pos, corporate_actions, *fill_date);

                // Compute capital gains using the adjusted position
                let (pnl, gain_type) =
                    compute_capital_gains(&pos, *fill_qty, *fill_price, *fill_date);

                total_realized_pnl = Money::inr(total_realized_pnl.amount() + pnl.amount());
                total_sold_qty += *fill_qty;

                match gain_type {
                    CapitalGainType::ShortTerm => {
                        short_term_pnl = Money::inr(short_term_pnl.amount() + pnl.amount());
                    }
                    CapitalGainType::LongTerm => {
                        long_term_pnl = Money::inr(long_term_pnl.amount() + pnl.amount());
                    }
                }
            }
        }

        TaxSummary {
            total_realized_pnl,
            short_term_pnl,
            long_term_pnl,
            total_sold_qty,
            period_start,
            period_end,
        }
    }
}

/// Validated result of a position-only fill, ready to commit infallibly.
struct PositionFillPlan {
    idx: Option<usize>,
    side: PositionSide,
    quantity: Quantity,
    entry: Price,
    pnl: Decimal,
}

// ---------------------------------------------------------------------------
// Event log, versioned snapshots (gap 0019 "Remaining #1")
// ---------------------------------------------------------------------------

/// Current [`PortfolioBookSnapshot`] schema version.
pub const PORTFOLIO_SNAPSHOT_SCHEMA_VERSION: u32 = 1;
/// Current [`DematSnapshot`] schema version.
pub const DEMAT_SNAPSHOT_SCHEMA_VERSION: u32 = 1;
/// Current [`CalendarSnapshot`] schema version.
pub const CALENDAR_SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// Errors applying portfolio events or restoring portfolio snapshots.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PortfolioLogError {
    /// Snapshot written by an unsupported schema version.
    #[error("unsupported snapshot schema version {found} (supported: {supported})")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },
    /// An event at `index` failed to replay.
    #[error("replay failed at event {index}: {cause}")]
    Replay {
        index: usize,
        cause: Box<PortfolioLogError>,
    },
    /// `AccountOpened` for an account that already exists.
    #[error("account already exists: {0}")]
    AccountExists(String),
    /// Event references an account that was never opened.
    #[error("unknown account: {0}")]
    UnknownAccount(String),
    /// Currency of an event does not match the account / book currency.
    #[error("currency mismatch: {0}")]
    CurrencyMismatch(String),
    /// A fill failed to apply.
    #[error("fill rejected: {0}")]
    Fill(#[from] AccountFillError),
}

/// A state-changing fact on the portfolio book. Every timestamp is injected by
/// the caller; replaying the same events yields byte-identical state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PortfolioEvent {
    AccountOpened {
        account_id: String,
        currency: Currency,
    },
    OrderFillApplied {
        account_id: String,
        instrument: InstrumentId,
        side: OrderSide,
        quantity: Quantity,
        price: Price,
        fee: Money,
        timestamp: DateTime<Utc>,
    },
    PositionFillApplied {
        account_id: String,
        instrument: InstrumentId,
        side: OrderSide,
        quantity: Quantity,
        price: Price,
        timestamp: DateTime<Utc>,
    },
    LotRecorded {
        account_id: String,
        lot: TaxLot,
    },
    LotsMatched {
        account_id: String,
        fill: LotFill,
    },
    CorporateActionApplied {
        account_id: String,
        action: CorporateAction,
        as_of: NaiveDate,
    },
    CashAdjusted {
        account_id: String,
        delta: Money,
        timestamp: DateTime<Utc>,
    },
}

/// Versioned, deterministic snapshot of the portfolio book (not the valuation
/// [`PortfolioSnapshot`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioBookSnapshot {
    pub schema_version: u32,
    pub base_currency: Currency,
    pub accounts: BTreeMap<String, AccountState>,
}

impl PortfolioState {
    /// Apply one event. On error the state is left unchanged.
    pub fn apply(&mut self, event: &PortfolioEvent) -> Result<(), PortfolioLogError> {
        fn acct<'a>(
            s: &'a mut PortfolioState,
            id: &str,
        ) -> Result<&'a mut AccountState, PortfolioLogError> {
            s.accounts
                .get_mut(id)
                .ok_or_else(|| PortfolioLogError::UnknownAccount(id.to_string()))
        }
        match event {
            PortfolioEvent::AccountOpened {
                account_id,
                currency,
            } => {
                if self.accounts.contains_key(account_id) {
                    return Err(PortfolioLogError::AccountExists(account_id.clone()));
                }
                self.accounts
                    .insert(account_id.clone(), AccountState::new(*currency, Vec::new()));
            }
            PortfolioEvent::OrderFillApplied {
                account_id,
                instrument,
                side,
                quantity,
                price,
                fee,
                timestamp,
            } => {
                acct(self, account_id)?
                    .apply_order_fill(instrument, *side, *quantity, *price, *fee, *timestamp)?;
            }
            PortfolioEvent::PositionFillApplied {
                account_id,
                instrument,
                side,
                quantity,
                price,
                timestamp,
            } => {
                acct(self, account_id)?
                    .apply_position_fill(instrument, *side, *quantity, *price, *timestamp)?;
            }
            PortfolioEvent::LotRecorded { account_id, lot } => {
                acct(self, account_id)?.record_lot(lot);
            }
            PortfolioEvent::LotsMatched { account_id, fill } => {
                acct(self, account_id)?.match_lots(fill);
            }
            PortfolioEvent::CorporateActionApplied {
                account_id,
                action,
                as_of,
            } => {
                acct(self, account_id)?
                    .apply_corporate_actions_to_lots(std::slice::from_ref(action), *as_of);
            }
            PortfolioEvent::CashAdjusted {
                account_id, delta, ..
            } => {
                let a = acct(self, account_id)?;
                if delta.currency() != a.cash.currency() {
                    return Err(PortfolioLogError::CurrencyMismatch(account_id.clone()));
                }
                a.cash = Money::new(a.cash.amount() + delta.amount(), a.cash.currency());
            }
        }
        Ok(())
    }

    /// Rebuild a book by replaying `events` onto an empty book.
    pub fn from_events(
        base_currency: Currency,
        events: impl IntoIterator<Item = PortfolioEvent>,
    ) -> Result<Self, PortfolioLogError> {
        let mut state = Self::new(base_currency);
        for (index, event) in events.into_iter().enumerate() {
            state
                .apply(&event)
                .map_err(|cause| PortfolioLogError::Replay {
                    index,
                    cause: Box::new(cause),
                })?;
        }
        Ok(state)
    }

    /// Versioned snapshot of the book.
    pub fn to_snapshot(&self) -> PortfolioBookSnapshot {
        PortfolioBookSnapshot {
            schema_version: PORTFOLIO_SNAPSHOT_SCHEMA_VERSION,
            base_currency: self.base_currency,
            accounts: self.accounts.clone(),
        }
    }

    /// Restore a book from a snapshot, rejecting unsupported versions.
    pub fn restore(snapshot: PortfolioBookSnapshot) -> Result<Self, PortfolioLogError> {
        if snapshot.schema_version != PORTFOLIO_SNAPSHOT_SCHEMA_VERSION {
            return Err(PortfolioLogError::UnsupportedSchemaVersion {
                found: snapshot.schema_version,
                supported: PORTFOLIO_SNAPSHOT_SCHEMA_VERSION,
            });
        }
        Ok(Self {
            accounts: snapshot.accounts,
            base_currency: snapshot.base_currency,
        })
    }
}

/// Versioned deterministic snapshot of [`DematHoldings`] (maps become vectors
/// sorted by instrument).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DematSnapshot {
    pub schema_version: u32,
    pub free: Vec<(InstrumentId, Quantity)>,
    pub blocked: Vec<(InstrumentId, Quantity)>,
    pub unsettled_receivables: Vec<UnsettledPosition>,
    pub unsettled_payables: Vec<UnsettledPosition>,
}

fn sorted_holdings(m: &HashMap<InstrumentId, Quantity>) -> Vec<(InstrumentId, Quantity)> {
    let mut v: Vec<_> = m.iter().map(|(k, q)| (k.clone(), *q)).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

impl DematHoldings {
    /// Versioned snapshot.
    pub fn to_snapshot(&self) -> DematSnapshot {
        DematSnapshot {
            schema_version: DEMAT_SNAPSHOT_SCHEMA_VERSION,
            free: sorted_holdings(&self.free),
            blocked: sorted_holdings(&self.blocked),
            unsettled_receivables: self.unsettled_receivables.clone(),
            unsettled_payables: self.unsettled_payables.clone(),
        }
    }

    /// Restore from a snapshot, rejecting unsupported versions.
    pub fn restore(snapshot: DematSnapshot) -> Result<Self, PortfolioLogError> {
        if snapshot.schema_version != DEMAT_SNAPSHOT_SCHEMA_VERSION {
            return Err(PortfolioLogError::UnsupportedSchemaVersion {
                found: snapshot.schema_version,
                supported: DEMAT_SNAPSHOT_SCHEMA_VERSION,
            });
        }
        Ok(Self {
            free: snapshot.free.into_iter().collect(),
            blocked: snapshot.blocked.into_iter().collect(),
            unsettled_receivables: snapshot.unsettled_receivables,
            unsettled_payables: snapshot.unsettled_payables,
        })
    }
}

impl From<DematHoldings> for DematSnapshot {
    fn from(h: DematHoldings) -> Self {
        h.to_snapshot()
    }
}

impl TryFrom<DematSnapshot> for DematHoldings {
    type Error = PortfolioLogError;
    fn try_from(s: DematSnapshot) -> Result<Self, Self::Error> {
        Self::restore(s)
    }
}

/// Versioned deterministic snapshot of [`ClearingCalendar`] (sorted holiday
/// lists).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSnapshot {
    pub schema_version: u32,
    pub trading_holidays: Vec<NaiveDate>,
    pub settlement_holidays: Vec<NaiveDate>,
}

fn flatten_holidays(m: &HashMap<i32, Vec<NaiveDate>>) -> Vec<NaiveDate> {
    let mut v: Vec<NaiveDate> = m.values().flatten().copied().collect();
    v.sort();
    v
}

fn group_holidays(v: &[NaiveDate]) -> HashMap<i32, Vec<NaiveDate>> {
    let mut m: HashMap<i32, Vec<NaiveDate>> = HashMap::new();
    for &d in v {
        m.entry(d.year()).or_default().push(d);
    }
    m
}

impl ClearingCalendar {
    /// Versioned snapshot.
    pub fn to_snapshot(&self) -> CalendarSnapshot {
        CalendarSnapshot {
            schema_version: CALENDAR_SNAPSHOT_SCHEMA_VERSION,
            trading_holidays: flatten_holidays(&self.trading_holidays),
            settlement_holidays: flatten_holidays(&self.settlement_holidays),
        }
    }

    /// Restore from a snapshot, rejecting unsupported versions.
    pub fn restore(snapshot: CalendarSnapshot) -> Result<Self, PortfolioLogError> {
        if snapshot.schema_version != CALENDAR_SNAPSHOT_SCHEMA_VERSION {
            return Err(PortfolioLogError::UnsupportedSchemaVersion {
                found: snapshot.schema_version,
                supported: CALENDAR_SNAPSHOT_SCHEMA_VERSION,
            });
        }
        Ok(Self {
            trading_holidays: group_holidays(&snapshot.trading_holidays),
            settlement_holidays: group_holidays(&snapshot.settlement_holidays),
        })
    }
}

impl From<ClearingCalendar> for CalendarSnapshot {
    fn from(c: ClearingCalendar) -> Self {
        c.to_snapshot()
    }
}

impl TryFrom<CalendarSnapshot> for ClearingCalendar {
    type Error = PortfolioLogError;
    fn try_from(s: CalendarSnapshot) -> Result<Self, Self::Error> {
        Self::restore(s)
    }
}
