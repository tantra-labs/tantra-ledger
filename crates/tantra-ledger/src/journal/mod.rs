//! # व्यापार・खातावही tantra-ledger-journal
//!
//! Double-entry general ledger for the Indian equity trading lifecycle and the
//! Indian statutory tax calculator (STT, GST, Stamp Duty, SEBI fees, DP
//! charges, exchange turnover fee).
//!
//! Pure zero-I/O: no sockets, no filesystem, no database drivers. Temporal
//! determinism: every entry receives an explicit `DateTime<Utc>` from the
//! caller; the library never mints a timestamp.
//!
//! # Migration notes (Tier 1B, `honba-kokoro-ledger` → `tantra-ledger-journal`)
//!
//! - The chart of accounts is now keyed by the strongly typed
//!   [`AccountCode`] (migrated out of the old facade repository layer into
//!   this, the ledger crate, where it belongs). The duplicated legacy account
//!   names (`CashAtBroker`, `IncomeRealizedPnL`, …) and the legacy
//!   `Account` enum were deleted; the aggregate helpers read exactly one
//!   canonical code each.
//! - [`Transaction`] and [`DoubleEntryLedger`] maps are keyed by
//!   [`AccountCode`], not `String`.
//! - The local `Exchange { Nse, Bse }` was deleted in favour of the canonical
//!   [`tantra_core::Exchange`]; `compute_charges` maps `Bse` to the BSE
//!   turnover rate and every other segment (NSE, NFO, MCX, CDS) to the NSE
//!   cash-segment rate until per-segment fee tables arrive with real
//!   exchange data.
//! - `TradeSide` is the canonical [`tantra_core::OrderSide`] (serde
//!   UPPERCASE) instead of a duplicate enum.
//! - The broker contract-note golden framework now lives in
//!   [`contract_notes`] as a pure library module: the `load_from_csv` /
//!   `load_from_json` filesystem loaders were dropped (zero-I/O gate), sample
//!   fixtures take an explicit `now: DateTime<Utc>` instead of querying the
//!   wall clock, and `generate_sample_csv` writes CSV text directly.
//! - The legacy floor-rounded statutory functions are retained verbatim for
//!   the paise-denominated contract-note fixtures; the newer canonical
//!   methods round half-even to 2 dp.

mod contract_notes;
mod margin;
pub mod segments;
pub mod statutory;

pub use margin::{CollateralBook, MAX_OPEN_MARGIN_BLOCKS, Pledge};

pub use contract_notes::{
    ComparisonResult, ContractNoteTrade, CsvRecord, GoldenTestReport, GoldenTestRunner,
    ProductType, generate_sample_csv, sample_total_charges_trade, sample_upstox_delivery_buy_trade,
    sample_upstox_option_buy_trade, sample_zerodha_delivery_buy_trade,
    sample_zerodha_intraday_sell_trade,
};

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};
use tantra_core::{Currency, Money, OrderSide};
use thiserror::Error;

/// Error types for ledger operations.
#[derive(Debug, Error)]
pub enum LedgerError {
    #[error("Invalid entry amount")]
    InvalidAmount,
    #[error("Duplicate entry ID: {0}")]
    DuplicateEntry(String),
    #[error("Insufficient balance")]
    InsufficientBalance,
    #[error("Unknown account: {0}")]
    UnknownAccount(String),
    /// The configured transaction cap was reached (fail closed, gap 0022).
    #[error("Transaction log capacity exceeded (limit {limit})")]
    CapacityExceeded { limit: usize },
    /// Cash at broker cannot cover the requested block / repayment.
    #[error("Insufficient cash: required {required}, available {available}")]
    InsufficientCash {
        required: Decimal,
        available: Decimal,
    },
    /// A margin block with this id is already open.
    #[error("Margin block already open: {0}")]
    DuplicateMarginBlock(String),
    /// No open margin block with this id.
    #[error("Unknown margin block: {0}")]
    UnknownMarginBlock(String),
    /// Haircut outside `0..=1` or a cash ratio outside `(0, 1]`.
    #[error("Invalid haircut or ratio")]
    InvalidRatio,
    /// Unpledge quantity exceeds what is pledged.
    #[error("Unpledge exceeds pledged quantity for {0}")]
    ExceedsPledged(String),
    /// No mark price supplied for a pledged instrument (never valued as zero).
    #[error("Missing mark price for pledged instrument {0}")]
    MissingMark(String),
    /// MTF repayment exceeds the outstanding funded amount.
    #[error("Repayment exceeds MTF outstanding {outstanding}")]
    ExceedsMtfOutstanding { outstanding: Decimal },
}

/// Side of the ledger on which an account kind normally carries its balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NormalSide {
    Debit,
    Credit,
}

/// Top-level classification of a chart-of-accounts code (its first
/// `:`-separated segment).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum AccountKind {
    Asset,
    Liability,
    Equity,
    Income,
    Expense,
}

impl AccountKind {
    /// The side on which this kind normally carries a positive balance.
    #[must_use]
    pub fn normal_side(self) -> NormalSide {
        match self {
            Self::Asset | Self::Expense => NormalSide::Debit,
            Self::Liability | Self::Equity | Self::Income => NormalSide::Credit,
        }
    }

    /// Balance expressed as positive on this kind's normal side: debits minus
    /// credits for debit-normal kinds, credits minus debits otherwise.
    #[must_use]
    pub fn signed_balance(self, debits: Decimal, credits: Decimal) -> Decimal {
        match self.normal_side() {
            NormalSide::Debit => debits - credits,
            NormalSide::Credit => credits - debits,
        }
    }

    fn from_root(root: &str) -> Option<Self> {
        match root {
            "Assets" => Some(Self::Asset),
            "Liabilities" => Some(Self::Liability),
            "Equity" => Some(Self::Equity),
            "Income" => Some(Self::Income),
            "Expenses" => Some(Self::Expense),
            _ => None,
        }
    }
}

/// Canonical ledger account code in the Chart of Accounts.
///
/// Migrated from the old facade repository layer: the shared-kernel
/// vocabulary this crate owns is the chart of accounts itself. The
/// associated constants are the single spelling of each account code; the
/// duplicated legacy short names (`CashAtBroker`, `IncomeRealizedPnL`, …)
/// were deleted rather than aliased.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct AccountCode(pub String);

impl AccountCode {
    pub const CASH_AT_BROKER: &'static str = "Assets:Cash:BrokerAccount";
    pub const HOLDINGS_EQUITY_DELIVERY: &'static str = "Assets:Holdings:EquityDelivery";
    pub const HOLDINGS_EQUITY_INTRADAY: &'static str = "Assets:Holdings:EquityIntraday";
    pub const HOLDINGS_OPTIONS: &'static str = "Assets:Holdings:Options";
    pub const HOLDINGS_FUTURES: &'static str = "Assets:Holdings:Futures";
    /// F&O carry-forward holdings (product `Normal`); futures vs options is not
    /// distinguishable from the product alone.
    pub const HOLDINGS_CARRYFORWARD: &'static str = "Assets:Holdings:Carryforward";
    pub const LIABILITIES_MARGIN_PAYABLE: &'static str = "Liabilities:MarginPayable";
    /// Cash earmarked as exchange/broker margin (still the account holder's asset).
    pub const ASSETS_MARGIN_BLOCKED: &'static str = "Assets:Cash:MarginBlocked";
    /// Margin Trading Facility funding owed to the broker (principal + accrued interest).
    pub const LIABILITIES_MTF_PAYABLE: &'static str = "Liabilities:MTFPayable";
    /// Interest expense on MTF funding.
    pub const EXPENSES_MTF_INTEREST: &'static str = "Expenses:MTFInterest";
    pub const OPENING_CAPITAL: &'static str = "Equity:OpeningCapital";
    pub const EXPENSES_BROKERAGE: &'static str = "Expenses:Brokerage";
    pub const EXPENSES_TAXES_STT: &'static str = "Expenses:Taxes:STT";
    pub const EXPENSES_TAXES_GST: &'static str = "Expenses:Taxes:GST";
    pub const EXPENSES_TAXES_STAMP_DUTY: &'static str = "Expenses:Taxes:StampDuty";
    pub const EXPENSES_EXCHANGE_FEES: &'static str = "Expenses:ExchangeFees";
    pub const EXPENSES_SEBI_FEES: &'static str = "Expenses:SEBIFees";
    pub const EXPENSES_DP_CHARGES: &'static str = "Expenses:DPCharges";
    /// A fee charged as one total, whose split into the accounts above is not known.
    pub const EXPENSES_FEES_UNITEMIZED: &'static str = "Expenses:FeesUnitemized";
    pub const INCOME_REALIZED_PNL: &'static str = "Income:RealizedPnL";
    pub const INCOME_DIVIDENDS: &'static str = "Income:Dividends";

    /// Holdings account for a product segment.
    #[must_use]
    pub fn holdings_for(product: ProductType) -> Self {
        Self::new(match product {
            ProductType::Delivery => Self::HOLDINGS_EQUITY_DELIVERY,
            ProductType::Intraday => Self::HOLDINGS_EQUITY_INTRADAY,
            ProductType::Options => Self::HOLDINGS_OPTIONS,
            ProductType::Futures => Self::HOLDINGS_FUTURES,
        })
    }

    /// Holdings account for an order/fill product (core plan 0009).
    #[must_use]
    pub fn holdings_for_product(product: tantra_core::Product) -> Self {
        use tantra_core::Product;
        Self::new(match product {
            Product::Delivery | Product::Mtf => Self::HOLDINGS_EQUITY_DELIVERY,
            Product::Intraday | Product::CoverOrder | Product::BracketOrder => {
                Self::HOLDINGS_EQUITY_INTRADAY
            }
            Product::Normal => Self::HOLDINGS_CARRYFORWARD,
        })
    }

    /// Wrap a raw chart-of-accounts code.
    #[must_use]
    pub fn new(code: impl Into<String>) -> Self {
        Self(code.into())
    }

    /// Validating constructor: non-empty, known kind root, no empty segments.
    pub fn try_new(code: impl Into<String>) -> Result<Self, LedgerError> {
        let code = code.into();
        if code.split(':').any(str::is_empty) || Self(code.clone()).kind().is_none() {
            return Err(LedgerError::UnknownAccount(code));
        }
        Ok(Self(code))
    }

    /// Account kind derived from the first segment, if it is a known root.
    #[must_use]
    pub fn kind(&self) -> Option<AccountKind> {
        AccountKind::from_root(self.0.split(':').next().unwrap_or_default())
    }

    /// Borrow the raw code.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for AccountCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<&str> for AccountCode {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl From<String> for AccountCode {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// A balanced double-entry journal transaction.
/// Every transaction has equal total debits and credits across the chart of accounts.
///
/// Fields are private: construct via [`Transaction::try_new`] (validating);
/// deserialization also validates.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "TransactionWire")]
pub struct Transaction {
    id: String,
    timestamp: DateTime<Utc>,
    #[serde(with = "decimal_map")]
    debits: BTreeMap<AccountCode, Decimal>,
    #[serde(with = "decimal_map")]
    credits: BTreeMap<AccountCode, Decimal>,
    description: String,
    /// Denomination of every leg; absent in older stored data, read as INR.
    #[serde(default)]
    currency: Currency,
}

/// Unvalidated wire form of [`Transaction`].
#[derive(serde::Deserialize)]
struct TransactionWire {
    id: String,
    timestamp: DateTime<Utc>,
    #[serde(with = "decimal_map")]
    debits: BTreeMap<AccountCode, Decimal>,
    #[serde(with = "decimal_map")]
    credits: BTreeMap<AccountCode, Decimal>,
    description: String,
    #[serde(default)]
    currency: Currency,
}

impl TryFrom<TransactionWire> for Transaction {
    type Error = LedgerError;

    fn try_from(w: TransactionWire) -> Result<Self, Self::Error> {
        Self::try_new_in(
            w.currency,
            w.id,
            w.timestamp,
            w.debits,
            w.credits,
            w.description,
        )
    }
}

/// Wire encoding for leg amounts: normalized canonical decimal strings.
mod decimal_map {
    use super::AccountCode;
    use rust_decimal::Decimal;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
    use std::collections::BTreeMap;

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<AccountCode, Decimal>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let encoded: BTreeMap<&AccountCode, String> = map
            .iter()
            .map(|(k, v)| (k, v.normalize().to_string()))
            .collect();
        encoded.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<AccountCode, Decimal>, D::Error> {
        let raw = BTreeMap::<AccountCode, String>::deserialize(deserializer)?;
        raw.into_iter()
            .map(|(k, v)| {
                v.parse::<Decimal>()
                    .map(|d| (k, d))
                    .map_err(D::Error::custom)
            })
            .collect()
    }
}

/// Journal event. Single variant today; this enum is the extensibility point
/// for future ledger facts (reversals, period closes, ...).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LedgerEvent {
    Posted { transaction: Transaction },
}

/// Current [`LedgerSnapshot`] schema version.
pub const LEDGER_SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// Durable ledger snapshot. Balances are a projection and are not stored;
/// they are rebuilt by replaying the transactions through `post`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LedgerSnapshot {
    pub schema_version: u32,
    pub transactions: Vec<Transaction>,
}

/// Errors restoring a ledger from a snapshot or event log.
#[derive(Debug, Error)]
pub enum LedgerLogError {
    #[error("unsupported ledger snapshot schema version {found} (supported: {supported})")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },
    #[error("ledger replay failed at entry {index}: {cause}")]
    Replay { index: usize, cause: String },
}

impl Transaction {
    /// Transaction identifier (unique per ledger).
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Posting timestamp.
    #[must_use]
    pub fn timestamp(&self) -> DateTime<Utc> {
        self.timestamp
    }

    /// Debit legs by account.
    #[must_use]
    pub fn debits(&self) -> &BTreeMap<AccountCode, Decimal> {
        &self.debits
    }

    /// Credit legs by account.
    #[must_use]
    pub fn credits(&self) -> &BTreeMap<AccountCode, Decimal> {
        &self.credits
    }

    /// Free-form description.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Currency of every leg.
    #[must_use]
    pub fn currency(&self) -> Currency {
        self.currency
    }

    /// Debit legs as [`Money`] in the transaction currency.
    pub fn debit_legs(&self) -> impl Iterator<Item = (&AccountCode, Money)> + '_ {
        let currency = self.currency;
        self.debits
            .iter()
            .map(move |(a, d)| (a, Money::new(*d, currency)))
    }

    /// Credit legs as [`Money`] in the transaction currency.
    pub fn credit_legs(&self) -> impl Iterator<Item = (&AccountCode, Money)> + '_ {
        let currency = self.currency;
        self.credits
            .iter()
            .map(move |(a, d)| (a, Money::new(*d, currency)))
    }

    /// Validating constructor for an INR transaction; see
    /// [`Transaction::try_new_in`] for other currencies.
    pub fn try_new(
        id: impl Into<String>,
        timestamp: DateTime<Utc>,
        debits: BTreeMap<AccountCode, Decimal>,
        credits: BTreeMap<AccountCode, Decimal>,
        description: impl Into<String>,
    ) -> Result<Self, LedgerError> {
        Self::try_new_in(Currency::Inr, id, timestamp, debits, credits, description)
    }

    /// Validating constructor for a transaction denominated in `currency`;
    /// see [`Transaction::validate`] rules.
    pub fn try_new_in(
        currency: Currency,
        id: impl Into<String>,
        timestamp: DateTime<Utc>,
        debits: BTreeMap<AccountCode, Decimal>,
        credits: BTreeMap<AccountCode, Decimal>,
        description: impl Into<String>,
    ) -> Result<Self, LedgerError> {
        let tx = Self {
            id: id.into(),
            timestamp,
            debits,
            credits,
            description: description.into(),
            currency,
        };
        tx.validate()?;
        Ok(tx)
    }

    /// Non-empty trimmed id, at least one debit and one credit leg, every leg
    /// positive, known account kinds, and equal totals.
    fn validate(&self) -> Result<(), LedgerError> {
        if self.id.trim().is_empty() || self.debits.is_empty() || self.credits.is_empty() {
            return Err(LedgerError::InvalidAmount);
        }
        for (account, amount) in self.debits.iter().chain(self.credits.iter()) {
            if account.kind().is_none() {
                return Err(LedgerError::UnknownAccount(account.0.clone()));
            }
            if *amount <= Decimal::ZERO {
                return Err(LedgerError::InvalidAmount);
            }
        }
        let total_debits: Decimal = self.debits.values().copied().sum();
        let total_credits: Decimal = self.credits.values().copied().sum();
        if total_debits != total_credits {
            return Err(LedgerError::InvalidAmount);
        }
        Ok(())
    }
}

impl Transaction {
    /// Build a validated transaction from [`Money`] legs (gap 0018(b)).
    ///
    /// Legs may be in any currency, but all legs on both sides must share
    /// one (else [`LedgerError::InvalidAmount`]); the transaction takes that
    /// currency. Repeated accounts on a side are summed; the remaining rules
    /// are those of [`Transaction::try_new_in`].
    ///
    /// # Errors
    /// [`LedgerError::InvalidAmount`] or [`LedgerError::UnknownAccount`].
    pub fn try_from_money_legs(
        id: impl Into<String>,
        timestamp: DateTime<Utc>,
        debits: impl IntoIterator<Item = (AccountCode, Money)>,
        credits: impl IntoIterator<Item = (AccountCode, Money)>,
        description: impl Into<String>,
    ) -> Result<Self, LedgerError> {
        fn collect(
            legs: impl IntoIterator<Item = (AccountCode, Money)>,
            currency: &mut Option<Currency>,
        ) -> Result<BTreeMap<AccountCode, Decimal>, LedgerError> {
            let mut out: BTreeMap<AccountCode, Decimal> = BTreeMap::new();
            for (account, money) in legs {
                if *currency.get_or_insert(money.currency()) != money.currency() {
                    return Err(LedgerError::InvalidAmount);
                }
                let slot = out.entry(account).or_insert(Decimal::ZERO);
                *slot = slot
                    .checked_add(money.amount())
                    .ok_or(LedgerError::InvalidAmount)?;
            }
            Ok(out)
        }
        let mut currency = None;
        let debits = collect(debits, &mut currency)?;
        let credits = collect(credits, &mut currency)?;
        Self::try_new_in(
            currency.unwrap_or_default(),
            id,
            timestamp,
            debits,
            credits,
            description,
        )
    }
}

/// Canonical Double-Entry General Ledger.
/// Enforces debit-credit equilibrium for every transaction and maintains
/// balance sheet integrity across the full Indian equity trading lifecycle.
#[derive(Debug, Clone, Default)]
pub struct DoubleEntryLedger {
    /// Denomination this ledger accepts (INR by default).
    currency: Currency,
    debit_balances: BTreeMap<AccountCode, Decimal>,
    credit_balances: BTreeMap<AccountCode, Decimal>,
    transactions: Vec<Transaction>,
    posted_ids: BTreeSet<String>,
    /// Optional cap on retained transactions; `None` = unbounded (default).
    max_transactions: Option<usize>,
    /// Open margin blocks (block id -> blocked amount), derived from the
    /// journal by [`Self::post`], so replay/restore rebuilds it.
    margin_blocks: BTreeMap<String, Money>,
}

impl DoubleEntryLedger {
    /// Create a new empty double-entry ledger (unbounded transaction log).
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an empty ledger that rejects the post that would exceed
    /// `max_transactions` with [`LedgerError::CapacityExceeded`] (fail
    /// closed: nothing is dropped or evicted). The caller owns rollover:
    /// snapshot via [`Self::to_snapshot`], persist, and start a new ledger.
    pub fn with_max_transactions(max_transactions: usize) -> Self {
        Self {
            max_transactions: Some(max_transactions),
            ..Self::default()
        }
    }

    /// Set the denomination this ledger accepts (builder; INR by default).
    #[must_use]
    pub fn with_currency(mut self, currency: Currency) -> Self {
        self.currency = currency;
        self
    }

    /// Denomination this ledger accepts.
    #[must_use]
    pub fn currency(&self) -> Currency {
        self.currency
    }

    /// Configured transaction cap, if any.
    pub fn max_transactions(&self) -> Option<usize> {
        self.max_transactions
    }

    /// Replay a transaction log through [`Self::post`]. The ledger takes the
    /// currency of the first transaction (INR for an empty log); a log that
    /// mixes currencies is refused.
    pub fn from_log(txs: impl IntoIterator<Item = Transaction>) -> Result<Self, LedgerError> {
        let mut ledger = Self::new();
        for tx in txs {
            ledger.adopt_currency_if_empty(&tx);
            ledger.post(tx)?;
        }
        Ok(ledger)
    }

    /// Before the first posting of a replay, take that transaction's currency.
    fn adopt_currency_if_empty(&mut self, tx: &Transaction) {
        if self.transactions.is_empty() {
            self.currency = tx.currency;
        }
    }

    /// Apply one journal event (post-through, all invariants re-checked).
    pub fn apply(&mut self, event: &LedgerEvent) -> Result<(), LedgerError> {
        match event {
            LedgerEvent::Posted { transaction } => self.post(transaction.clone()),
        }
    }

    /// Rebuild a ledger by replaying events; errors carry the failing index.
    /// The currency is taken from the first transaction, as in [`Self::from_log`].
    pub fn from_events(
        events: impl IntoIterator<Item = LedgerEvent>,
    ) -> Result<Self, LedgerLogError> {
        let mut ledger = Self::new();
        for (index, event) in events.into_iter().enumerate() {
            let LedgerEvent::Posted { transaction } = &event;
            ledger.adopt_currency_if_empty(transaction);
            ledger.apply(&event).map_err(|e| LedgerLogError::Replay {
                index,
                cause: e.to_string(),
            })?;
        }
        Ok(ledger)
    }

    /// Snapshot the posted transactions (balances are not stored).
    #[must_use]
    pub fn to_snapshot(&self) -> LedgerSnapshot {
        LedgerSnapshot {
            schema_version: LEDGER_SNAPSHOT_SCHEMA_VERSION,
            transactions: self.transactions.clone(),
        }
    }

    /// Restore from a snapshot, replaying every transaction through `post`.
    pub fn restore(snapshot: LedgerSnapshot) -> Result<Self, LedgerLogError> {
        if snapshot.schema_version != LEDGER_SNAPSHOT_SCHEMA_VERSION {
            return Err(LedgerLogError::UnsupportedSchemaVersion {
                found: snapshot.schema_version,
                supported: LEDGER_SNAPSHOT_SCHEMA_VERSION,
            });
        }
        Self::from_events(
            snapshot
                .transactions
                .into_iter()
                .map(|transaction| LedgerEvent::Posted { transaction }),
        )
    }

    /// Debit-side balances per account.
    pub fn debit_balances(&self) -> &BTreeMap<AccountCode, Decimal> {
        &self.debit_balances
    }

    /// Credit-side balances per account.
    pub fn credit_balances(&self) -> &BTreeMap<AccountCode, Decimal> {
        &self.credit_balances
    }

    /// Posted transactions in posting order.
    pub fn transactions(&self) -> &[Transaction] {
        &self.transactions
    }

    /// Post a validated transaction. Atomic: on error nothing is mutated.
    /// Errors: `InvalidAmount` (unbalanced/empty/non-positive leg),
    /// `UnknownAccount`, `DuplicateEntry` (reused id).
    pub fn post(&mut self, transaction: Transaction) -> Result<(), LedgerError> {
        transaction.validate()?;
        if transaction.currency != self.currency {
            return Err(LedgerError::InvalidAmount);
        }
        if self.posted_ids.contains(&transaction.id) {
            return Err(LedgerError::DuplicateEntry(transaction.id));
        }
        if let Some(limit) = self.max_transactions
            && self.transactions.len() >= limit
        {
            return Err(LedgerError::CapacityExceeded { limit });
        }

        for (account, amount) in &transaction.debits {
            *self.debit_balances.entry(account.clone()).or_default() += *amount;
        }
        for (account, amount) in &transaction.credits {
            *self.credit_balances.entry(account.clone()).or_default() += *amount;
        }

        self.posted_ids.insert(transaction.id.clone());
        self.track_margin_block(&transaction);
        self.transactions.push(transaction);
        Ok(())
    }

    /// Total sum of all debits posted across all accounts.
    pub fn total_debits(&self) -> Decimal {
        self.debit_balances.values().copied().sum()
    }

    /// Total sum of all credits posted across all accounts.
    pub fn total_credits(&self) -> Decimal {
        self.credit_balances.values().copied().sum()
    }

    /// Net debit balance for an account (Debits - Credits).
    pub fn net_debit_balance(&self, account: &AccountCode) -> Decimal {
        let debits = self
            .debit_balances
            .get(account)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let credits = self
            .credit_balances
            .get(account)
            .copied()
            .unwrap_or(Decimal::ZERO);
        debits - credits
    }

    /// Balance positive on the account kind's normal side (see
    /// [`AccountKind::signed_balance`]); unknown roots fall back to
    /// [`Self::net_debit_balance`].
    pub fn natural_balance(&self, account: &AccountCode) -> Decimal {
        match account.kind() {
            Some(kind) => {
                let debits = self
                    .debit_balances
                    .get(account)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                let credits = self
                    .credit_balances
                    .get(account)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                kind.signed_balance(debits, credits)
            }
            None => self.net_debit_balance(account),
        }
    }

    /// Net credit balance for an account (Credits - Debits).
    pub fn net_credit_balance(&self, account: &AccountCode) -> Decimal {
        let debits = self
            .debit_balances
            .get(account)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let credits = self
            .credit_balances
            .get(account)
            .copied()
            .unwrap_or(Decimal::ZERO);
        credits - debits
    }

    /// Current cash balance at broker.
    pub fn cash_balance(&self) -> Decimal {
        self.net_debit_balance(&AccountCode::new(AccountCode::CASH_AT_BROKER))
    }

    /// Current holdings at acquisition cost.
    pub fn holdings_balance(&self) -> Decimal {
        self.net_debit_balance(&AccountCode::new(AccountCode::HOLDINGS_EQUITY_DELIVERY))
    }

    /// Current holdings at acquisition cost across every product account.
    pub fn total_holdings_balance(&self) -> Decimal {
        [
            ProductType::Delivery,
            ProductType::Intraday,
            ProductType::Options,
            ProductType::Futures,
        ]
        .into_iter()
        .map(|p| self.net_debit_balance(&AccountCode::holdings_for(p)))
        .sum::<Decimal>()
            + self.net_debit_balance(&AccountCode::new(AccountCode::HOLDINGS_CARRYFORWARD))
    }

    /// Opening equity / capital deposited.
    pub fn opening_capital(&self) -> Decimal {
        self.net_credit_balance(&AccountCode::new(AccountCode::OPENING_CAPITAL))
    }

    /// Realized PnL from trades.
    pub fn realized_pnl(&self) -> Decimal {
        self.net_credit_balance(&AccountCode::new(AccountCode::INCOME_REALIZED_PNL))
    }

    /// Brokerage incurred.
    pub fn brokerage(&self) -> Decimal {
        self.net_debit_balance(&AccountCode::new(AccountCode::EXPENSES_BROKERAGE))
    }

    /// Statutory charges incurred (STT + Stamp Duty + Exchange Fees + SEBI Fees + GST + DP Charges).
    pub fn statutory_charges(&self) -> Decimal {
        [
            AccountCode::EXPENSES_TAXES_STT,
            AccountCode::EXPENSES_TAXES_STAMP_DUTY,
            AccountCode::EXPENSES_EXCHANGE_FEES,
            AccountCode::EXPENSES_SEBI_FEES,
            AccountCode::EXPENSES_TAXES_GST,
            AccountCode::EXPENSES_DP_CHARGES,
        ]
        .into_iter()
        .map(AccountCode::new)
        .map(|code| self.net_debit_balance(&code))
        .sum()
    }

    /// Fees incurred that were reported only as a total.
    pub fn unitemized_fees(&self) -> Decimal {
        self.net_debit_balance(&AccountCode::new(AccountCode::EXPENSES_FEES_UNITEMIZED))
    }

    /// Verifies the fundamental balance sheet accounting identity:
    /// Cash + Holdings == Opening Capital + Realized PnL - Statutory Charges - Brokerage
    /// - Unitemized Fees
    pub fn verify_accounting_identity(&self) -> Result<(), (Decimal, Decimal)> {
        let lhs =
            self.cash_balance() + self.total_holdings_balance() + self.blocked_margin_amount();
        let rhs = self.opening_capital() + self.realized_pnl()
            - self.statutory_charges()
            - self.brokerage()
            - self.unitemized_fees()
            + self.mtf_outstanding_amount()
            - self.mtf_interest_amount();
        if lhs == rhs { Ok(()) } else { Err((lhs, rhs)) }
    }

    /// Verifies the universal double-entry identity:
    /// sum(Debits) == sum(Credits)
    pub fn verify_double_entry_balance(&self) -> bool {
        self.total_debits() == self.total_credits()
    }

    /// Helper to record opening capital deposit.
    pub fn record_opening_capital(
        &mut self,
        tx_id: &str,
        timestamp: DateTime<Utc>,
        amount: Decimal,
    ) -> Result<(), LedgerError> {
        let mut debits = BTreeMap::new();
        debits.insert(AccountCode::new(AccountCode::CASH_AT_BROKER), amount);
        let mut credits = BTreeMap::new();
        credits.insert(AccountCode::new(AccountCode::OPENING_CAPITAL), amount);

        self.post(Transaction {
            id: tx_id.to_string(),
            timestamp,
            debits,
            credits,
            description: "Opening capital deposit".to_string(),
            currency: self.currency,
        })
    }

    /// Helper to record an equity (delivery) buy execution with statutory charges.
    pub fn record_buy(
        &mut self,
        tx_id: &str,
        timestamp: DateTime<Utc>,
        notional: Decimal,
        charges: &TaxBreakdown,
    ) -> Result<(), LedgerError> {
        self.record_buy_for(ProductType::Delivery, tx_id, timestamp, notional, charges)
    }

    /// Helper to record a buy execution booked to the product's holdings account.
    pub fn record_buy_for(
        &mut self,
        product: ProductType,
        tx_id: &str,
        timestamp: DateTime<Utc>,
        notional: Decimal,
        charges: &TaxBreakdown,
    ) -> Result<(), LedgerError> {
        let total_charges = charges.total();
        let total_cash = notional + total_charges;

        let mut debits = BTreeMap::new();
        debits.insert(AccountCode::holdings_for(product), notional);
        if charges.brokerage > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_BROKERAGE),
                charges.brokerage,
            );
        }
        if charges.stt > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_TAXES_STT),
                charges.stt,
            );
        }
        if charges.stamp_duty > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_TAXES_STAMP_DUTY),
                charges.stamp_duty,
            );
        }
        if charges.exchange_turnover > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_EXCHANGE_FEES),
                charges.exchange_turnover,
            );
        }
        if charges.sebi_turnover > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_SEBI_FEES),
                charges.sebi_turnover,
            );
        }
        if charges.gst > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_TAXES_GST),
                charges.gst,
            );
        }
        if charges.dp_charge > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_DP_CHARGES),
                charges.dp_charge,
            );
        }

        let mut credits = BTreeMap::new();
        credits.insert(AccountCode::new(AccountCode::CASH_AT_BROKER), total_cash);

        self.post(Transaction {
            id: tx_id.to_string(),
            timestamp,
            debits,
            credits,
            description: product_description("buy", product),
            currency: self.currency,
        })
    }

    /// Helper to record an equity (delivery) sell execution with cost-basis relief, realized PnL, and statutory charges.
    pub fn record_sell(
        &mut self,
        tx_id: &str,
        timestamp: DateTime<Utc>,
        proceeds: Decimal,
        cost_basis: Decimal,
        charges: &TaxBreakdown,
    ) -> Result<(), LedgerError> {
        self.record_sell_for(
            ProductType::Delivery,
            tx_id,
            timestamp,
            proceeds,
            cost_basis,
            charges,
        )
    }

    /// Helper to record a sell execution relieving the product's holdings account.
    ///
    /// Requires an existing long position; to open a short (no cost basis)
    /// use [`Self::record_short_open_for`].
    pub fn record_sell_for(
        &mut self,
        product: ProductType,
        tx_id: &str,
        timestamp: DateTime<Utc>,
        proceeds: Decimal,
        cost_basis: Decimal,
        charges: &TaxBreakdown,
    ) -> Result<(), LedgerError> {
        let total_charges = charges.total();
        let pnl = proceeds - cost_basis;

        let mut debits = BTreeMap::new();
        let mut credits = BTreeMap::new();

        if proceeds >= total_charges {
            let cash_received = proceeds - total_charges;
            if cash_received > Decimal::ZERO {
                debits.insert(AccountCode::new(AccountCode::CASH_AT_BROKER), cash_received);
            }
        } else {
            let cash_deficit = total_charges - proceeds;
            credits.insert(AccountCode::new(AccountCode::CASH_AT_BROKER), cash_deficit);
        }
        if charges.brokerage > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_BROKERAGE),
                charges.brokerage,
            );
        }
        if charges.stt > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_TAXES_STT),
                charges.stt,
            );
        }
        if charges.stamp_duty > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_TAXES_STAMP_DUTY),
                charges.stamp_duty,
            );
        }
        if charges.exchange_turnover > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_EXCHANGE_FEES),
                charges.exchange_turnover,
            );
        }
        if charges.sebi_turnover > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_SEBI_FEES),
                charges.sebi_turnover,
            );
        }
        if charges.gst > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_TAXES_GST),
                charges.gst,
            );
        }
        if charges.dp_charge > Decimal::ZERO {
            debits.insert(
                AccountCode::new(AccountCode::EXPENSES_DP_CHARGES),
                charges.dp_charge,
            );
        }

        credits.insert(AccountCode::holdings_for(product), cost_basis);

        if pnl >= Decimal::ZERO {
            if pnl > Decimal::ZERO {
                credits.insert(AccountCode::new(AccountCode::INCOME_REALIZED_PNL), pnl);
            }
        } else {
            let loss = -pnl;
            debits.insert(AccountCode::new(AccountCode::INCOME_REALIZED_PNL), loss);
        }

        self.post(Transaction {
            id: tx_id.to_string(),
            timestamp,
            debits,
            credits,
            description: product_description("sell", product),
            currency: self.currency,
        })
    }

    /// Open a short: sale proceeds are received in cash and the product's
    /// holdings account is credited (a negative holdings balance) by
    /// `proceeds`. No PnL is realized until [`Self::record_short_cover_for`].
    pub fn record_short_open_for(
        &mut self,
        product: ProductType,
        tx_id: &str,
        timestamp: DateTime<Utc>,
        proceeds: Decimal,
        charges: &TaxBreakdown,
    ) -> Result<(), LedgerError> {
        if proceeds <= Decimal::ZERO {
            return Err(LedgerError::InvalidAmount);
        }
        let total_charges = charges.total();
        let mut debits = charge_debits(charges);
        let mut credits = BTreeMap::new();
        if proceeds >= total_charges {
            let cash_received = proceeds - total_charges;
            if cash_received > Decimal::ZERO {
                debits.insert(AccountCode::new(AccountCode::CASH_AT_BROKER), cash_received);
            }
        } else {
            credits.insert(
                AccountCode::new(AccountCode::CASH_AT_BROKER),
                total_charges - proceeds,
            );
        }
        credits.insert(AccountCode::holdings_for(product), proceeds);
        self.post(Transaction {
            id: tx_id.to_string(),
            timestamp,
            debits,
            credits,
            description: product_description("short open", product),
            currency: self.currency,
        })
    }

    /// Cover (fully or partially) a short: pay `cover_cost` plus charges in
    /// cash, debit the holdings account by `short_basis` (the proceeds being
    /// relieved) and book `short_basis - cover_cost` as realized PnL.
    pub fn record_short_cover_for(
        &mut self,
        product: ProductType,
        tx_id: &str,
        timestamp: DateTime<Utc>,
        cover_cost: Decimal,
        short_basis: Decimal,
        charges: &TaxBreakdown,
    ) -> Result<(), LedgerError> {
        if cover_cost <= Decimal::ZERO || short_basis <= Decimal::ZERO {
            return Err(LedgerError::InvalidAmount);
        }
        let pnl = short_basis - cover_cost;
        let mut debits = charge_debits(charges);
        let mut credits = BTreeMap::new();
        credits.insert(
            AccountCode::new(AccountCode::CASH_AT_BROKER),
            cover_cost + charges.total(),
        );
        debits.insert(AccountCode::holdings_for(product), short_basis);
        if pnl > Decimal::ZERO {
            credits.insert(AccountCode::new(AccountCode::INCOME_REALIZED_PNL), pnl);
        } else if pnl < Decimal::ZERO {
            debits.insert(AccountCode::new(AccountCode::INCOME_REALIZED_PNL), -pnl);
        }
        self.post(Transaction {
            id: tx_id.to_string(),
            timestamp,
            debits,
            credits,
            description: product_description("short cover", product),
            currency: self.currency,
        })
    }
}

/// Expense debit legs for each positive statutory charge component.
fn charge_debits(charges: &TaxBreakdown) -> BTreeMap<AccountCode, Decimal> {
    let parts = [
        (AccountCode::EXPENSES_BROKERAGE, charges.brokerage),
        (AccountCode::EXPENSES_TAXES_STT, charges.stt),
        (AccountCode::EXPENSES_TAXES_STAMP_DUTY, charges.stamp_duty),
        (
            AccountCode::EXPENSES_EXCHANGE_FEES,
            charges.exchange_turnover,
        ),
        (AccountCode::EXPENSES_SEBI_FEES, charges.sebi_turnover),
        (AccountCode::EXPENSES_TAXES_GST, charges.gst),
        (AccountCode::EXPENSES_DP_CHARGES, charges.dp_charge),
    ];
    parts
        .into_iter()
        .filter(|(_, amount)| *amount > Decimal::ZERO)
        .map(|(code, amount)| (AccountCode::new(code), amount))
        .collect()
}

/// Journal description; delivery keeps the legacy wording.
fn product_description(side: &str, product: ProductType) -> String {
    let label = match product {
        ProductType::Delivery => return format!("Equity {side} execution"),
        ProductType::Intraday => "INTRADAY",
        ProductType::Options => "OPTIONS",
        ProductType::Futures => "FUTURES",
    };
    format!("Equity {side} execution ({label})")
}

/// Indian statutory tax calculator.
/// Computes STT, GST, Stamp Duty, SEBI fees, and DP charges per SEBI
/// and Finance Act rules for equity, F&O, and commodity derivatives.
pub struct TaxCalculator;

impl TaxCalculator {
    pub fn stt(delivery: bool, price: Decimal, quantity: Decimal) -> Decimal {
        let rate = if delivery {
            Decimal::from(1i64) / Decimal::from(1000i64) // 0.1%
        } else {
            Decimal::from(1i64) / Decimal::from(4000i64) // 0.025%
        };

        let notional = price * quantity;
        (notional * rate).floor()
    }

    #[allow(non_snake_case)]
    pub fn GST(brokerage: Decimal, exchange_charges: Decimal, sebi_fees: Decimal) -> Decimal {
        let total = brokerage + exchange_charges + sebi_fees;
        (total * Decimal::from(18i64) / Decimal::from(100i64)).floor()
    }

    pub fn stamp_duty(price: Decimal, quantity: Decimal, buy: bool) -> Decimal {
        let rate = if buy {
            Decimal::from(15i64) / Decimal::from(100000i64) // 0.015%
        } else {
            Decimal::from(0i64)
        };
        (price * quantity * rate).floor()
    }

    pub fn sebi_turnover_charges(turnover: Decimal) -> Decimal {
        (turnover * Decimal::from(10i64) / Decimal::from(10_000_000i32)).floor()
    }

    pub fn dp_charges(is_delivery_sale: bool) -> Decimal {
        let base = Decimal::from(1350i64) / Decimal::from(100i64); // ₹13.50
        let gst_rate = Decimal::from(18i64) / Decimal::from(100i64);

        if is_delivery_sale {
            let gst = (base * gst_rate).floor();
            base + gst
        } else {
            Decimal::from(0i64)
        }
    }
}

/// Canonical itemized statutory fee breakdown — the result DTO for
/// [`TaxCalculator::compute_charges`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TaxBreakdown {
    pub brokerage: Decimal,
    pub stt: Decimal,
    pub stamp_duty: Decimal,
    pub exchange_turnover: Decimal,
    pub sebi_turnover: Decimal,
    pub gst: Decimal,
    pub dp_charge: Decimal,
}

impl TaxBreakdown {
    /// Total aggregate transaction cost in INR.
    pub fn total(&self) -> Decimal {
        self.brokerage
            + self.stt
            + self.stamp_duty
            + self.exchange_turnover
            + self.sebi_turnover
            + self.gst
            + self.dp_charge
    }

    /// Accumulate another breakdown into self.
    pub fn add_assign(&mut self, other: &TaxBreakdown) {
        self.brokerage += other.brokerage;
        self.stt += other.stt;
        self.stamp_duty += other.stamp_duty;
        self.exchange_turnover += other.exchange_turnover;
        self.sebi_turnover += other.sebi_turnover;
        self.gst += other.gst;
        self.dp_charge += other.dp_charge;
    }
}

/// Canonical rounding rule for every canonical `TaxCalculator` method below:
/// round-to-nearest-2dp (banker's / round-half-to-even via
/// `Decimal::round_dp`). Deliberate departure from the legacy floor-based
/// methods above, which are retained verbatim for the paise-denominated
/// contract-note fixtures.
fn round_inr(amount: Decimal) -> Decimal {
    amount.round_dp(2)
}

impl TaxCalculator {
    /// Brokerage: percentage of notional, capped at a flat ceiling.
    /// 0.03% of notional, capped at ₹20 per executed order.
    pub fn brokerage(notional: Decimal) -> Decimal {
        if notional <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        let raw = notional * Decimal::new(3, 4); // 0.0003 = 0.03%
        round_inr(raw.min(Decimal::from(20)))
    }

    /// NSE cash-segment exchange turnover charge: 0.00297% of notional.
    pub fn nse_turnover_charges(turnover: Decimal) -> Decimal {
        if turnover <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        round_inr(turnover * Decimal::new(297, 7)) // 0.0000297
    }

    /// BSE cash-segment exchange turnover charge: 0.00375% of notional.
    pub fn bse_turnover_charges(turnover: Decimal) -> Decimal {
        if turnover <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        round_inr(turnover * Decimal::new(375, 7)) // 0.0000375
    }

    /// SEBI regulatory turnover fee: ₹10 per crore of turnover.
    pub fn sebi_fee(turnover: Decimal) -> Decimal {
        if turnover <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        round_inr(turnover * Decimal::new(1, 6)) // 0.000001
    }

    /// Securities Transaction Tax, correctly gated by side AND product type.
    ///
    /// Fixes the real bug in the legacy `stt(delivery: bool, ...)`: that
    /// method has no side parameter and charges the intraday rate
    /// unconditionally whenever `delivery == false`, including on BUY
    /// orders. Real STT only ever charges Intraday/Futures/Options STT on
    /// the SELL leg; Delivery STT is charged on BOTH legs.
    ///
    /// Rates are the Finance Act 2026 schedule effective 2026-04-01
    /// (NSE/FATAX/73524): futures sell 0.05% (raised from 0.02%) and options
    /// sell 0.15% of premium (raised from 0.1%).
    pub fn stt_charge(side: OrderSide, product: ProductType, notional: Decimal) -> Decimal {
        if notional <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        let is_sell = side == OrderSide::Sell;
        let rate = match product {
            ProductType::Delivery => Decimal::new(1, 3), // 0.1%, both sides
            ProductType::Intraday if is_sell => Decimal::new(25, 5), // 0.025%
            ProductType::Futures if is_sell => Decimal::new(5, 4), // 0.05%
            ProductType::Options if is_sell => Decimal::new(15, 4), // 0.15% of premium
            _ => return Decimal::ZERO,
        };
        round_inr(notional * rate)
    }

    /// Stamp duty, gated by product type. Applies on the BUY side only
    /// (per the Indian Stamp Act amendment effective July 2020), with
    /// rates that vary by product.
    pub fn stamp_duty_charge(side: OrderSide, product: ProductType, notional: Decimal) -> Decimal {
        if notional <= Decimal::ZERO || side == OrderSide::Sell {
            return Decimal::ZERO;
        }
        let rate = match product {
            ProductType::Delivery => Decimal::new(15, 5), // 0.015%
            ProductType::Intraday => Decimal::new(3, 5),  // 0.003%
            ProductType::Futures => Decimal::new(2, 5),   // 0.002%
            ProductType::Options => Decimal::new(3, 5),   // 0.003%
        };
        round_inr(notional * rate)
    }

    /// Depository Participant charge: a flat fee on the first Delivery
    /// sell of the day for a given scrip. Zero on buys, zero on
    /// non-Delivery products, zero on subsequent sells of the same scrip
    /// the same day. Unlike the legacy `dp_charges`, this returns the RAW
    /// flat fee (no GST pre-folded in) — GST on the DP charge is applied
    /// via `gst_charge`'s taxable base instead.
    pub fn dp_charge(side: OrderSide, product: ProductType, is_first_sell_of_day: bool) -> Decimal {
        if side == OrderSide::Sell && product == ProductType::Delivery && is_first_sell_of_day {
            Decimal::new(1350, 2) // ₹13.50
        } else {
            Decimal::ZERO
        }
    }

    /// GST: 18% on (brokerage + exchange turnover + SEBI turnover + DP charge).
    ///
    /// Explicit judgment call: the legacy `GST(brokerage, exchange_charges,
    /// sebi_fees)` omits `dp_charge` from the taxable base, but the canonical
    /// cost model includes it (`gst_taxable = brokerage + exchange_turnover +
    /// sebi_turnover + dp_charge`). This canonical method follows the cost
    /// model's composition for research-live parity.
    pub fn gst_charge(
        brokerage: Decimal,
        exchange_turnover: Decimal,
        sebi_turnover: Decimal,
        dp_charge: Decimal,
    ) -> Decimal {
        let taxable = brokerage + exchange_turnover + sebi_turnover + dp_charge;
        round_inr(taxable * Decimal::new(18, 2)) // 18%
    }

    /// Single entry point: compute every statutory charge for one fill.
    /// `price` and `quantity` are both plain rupee-denominated `Decimal`
    /// values (consistent with `tantra_core::Price`/`Quantity`, not paise);
    /// `notional = price * quantity`.
    ///
    /// Exchange selection maps the canonical [`tantra_core::Exchange`] onto
    /// the per-segment exchange turnover tables: `Exchange::Nse` and
    /// `Exchange::Bse` use the two cash-segment rates; the derivative
    /// segments `Nfo`, `Mcx` and `Cds` look their per-side rate up from
    /// `tantra-market-compute::finance::india::costs::segments` (the Decimal tariff
    /// tables fed by plan 0005's researched exchange circulars) keyed by
    /// product — the NSE cash-segment fallback is gone (gap 0009).
    pub fn compute_charges(
        side: OrderSide,
        product: ProductType,
        exchange: tantra_core::Exchange,
        price: Decimal,
        quantity: Decimal,
        is_first_sell_of_day: bool,
    ) -> TaxBreakdown {
        if price <= Decimal::ZERO || quantity <= Decimal::ZERO {
            return TaxBreakdown::default();
        }
        let notional = price * quantity;

        let brokerage = Self::brokerage(notional);
        let stt = Self::stt_charge(side, product, notional);
        let stamp_duty = Self::stamp_duty_charge(side, product, notional);
        let exchange_turnover = match exchange {
            tantra_core::Exchange::Nse => Self::nse_turnover_charges(notional),
            tantra_core::Exchange::Bse => Self::bse_turnover_charges(notional),
            // NFO / MCX / CDS: per-segment rate from tantra-market-compute.
            tantra_core::Exchange::Nfo
            | tantra_core::Exchange::Mcx
            | tantra_core::Exchange::Cds => {
                let segment_product = if product == ProductType::Options {
                    segments::SegmentProduct::Options
                } else {
                    segments::SegmentProduct::Futures
                };
                segments::exchange_turnover_charge(exchange, segment_product, notional)
            }
        };
        let sebi_turnover = Self::sebi_fee(notional);
        let dp_charge = Self::dp_charge(side, product, is_first_sell_of_day);
        let gst = Self::gst_charge(brokerage, exchange_turnover, sebi_turnover, dp_charge);

        TaxBreakdown {
            brokerage,
            stt,
            stamp_duty,
            exchange_turnover,
            sebi_turnover,
            gst,
            dp_charge,
        }
    }
}
