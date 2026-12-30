//! Pure Domain Repository Traits & DDD Interfaces.
//!
//! Ported from `honba-kokoro/src/repository.rs` (migration guide Fix 5) with
//! the Tier 1B deduplication fixes:
//! - The strongly typed identifiers (`AccountId`, `AlgoId`,
//!   `ClientOrderId`, `TransactionId`) and [`FillReport`] are no longer
//!   duplicated here — they are the canonical [`tantra_core`] types.
//! - [`AccountCode`] and the chart of accounts live in
//!   [`crate::journal`]; this module re-exports it.
//! - [`TaxLot`], [`MatchedLot`] and [`LotFill`] live in
//!   [`crate::portfolio`]; the matching logic is delegated to the
//!   [`crate::portfolio::AccountState`] aggregate instead of being
//!   re-implemented in the repository.
//!
//! The in-memory implementations are the reference mocks for pure domain
//! simulation and tests. Traits are object-safe (`Send + Sync`) with pure
//! zero-I/O semantics; no persistence driver (`sqlx` et al.) leaks in here.

use std::collections::{BTreeMap, HashMap};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::portfolio::{AccountState, LotFill, MatchedLot, TaxLot};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tantra_core::{
    AccountId, AlgoId, ClientOrderId, Currency, FillReport, InstrumentId, Money, OrderSide,
    OrderStatus, OrderType, OrderVariety, Price, Product, Quantity, TimeInForce, TransactionId,
};
use thiserror::Error;

/// Canonical ledger account code in the Chart of Accounts (owned by the
/// journal crate; re-exported here as part of the domain vocabulary).
pub use crate::journal::AccountCode;
use crate::journal::Transaction;

// ——————————————————————————————————————————————————————————————————————————
// Domain Error
// ——————————————————————————————————————————————————————————————————————————

/// Comprehensive domain-layer error enumeration.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    #[error("Entity not found: {0}")]
    NotFound(String),
    #[error("Validation error: {0}")]
    Validation(String),
    #[error("Unbalanced ledger: debits total {0} != credits total {1}")]
    UnbalancedLedger(Decimal, Decimal),
    #[error("Insufficient balance: {0}")]
    InsufficientBalance(String),
    #[error("Illegal state transition: {0}")]
    IllegalStateTransition(String),
    #[error("Concurrency collision: {0}")]
    ConcurrencyConflict(String),
    #[error("Storage failure: {0}")]
    Storage(String),
}

// ——————————————————————————————————————————————————————————————————————————
// Domain Aggregates & Records
// ——————————————————————————————————————————————————————————————————————————

/// Canonical order record stored and queried via [`OrderRepository`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRecord {
    pub client_order_id: ClientOrderId,
    pub broker_order_id: Option<String>,
    pub algo_id: Option<AlgoId>,
    pub account_id: AccountId,
    pub instrument: InstrumentId,
    pub side: OrderSide,
    pub order_type: OrderType,
    pub time_in_force: TimeInForce,
    pub price: Option<Price>,
    pub quantity: Quantity,
    pub filled_quantity: Quantity,
    pub avg_fill_price: Option<Price>,
    pub status: OrderStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Product the order was placed under (absent in legacy records).
    #[serde(default)]
    pub product: Option<Product>,
    /// Order variety (absent in legacy records).
    #[serde(default)]
    pub variety: Option<OrderVariety>,
    /// Trigger price for stop orders (absent in legacy records).
    #[serde(default)]
    pub trigger_price: Option<Price>,
}

impl OrderRecord {
    pub fn is_active(&self) -> bool {
        matches!(
            self.status,
            OrderStatus::PendingNew | OrderStatus::New | OrderStatus::PartiallyFilled
        )
    }
}

/// Canonical account record stored and queried via [`AccountRepository`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    pub account_id: AccountId,
    pub algo_id: Option<AlgoId>,
    pub cash: Money,
    pub status: String,
    pub updated_at: DateTime<Utc>,
}

pub use tantra_core::PositionRecord;

/// Double-entry posting side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostingSide {
    Debit,
    Credit,
}

/// Monotonic per-record version for optimistic concurrency: `0` means the
/// record does not exist yet; every successful save increments it by one.
pub type RecordVersion = u64;

fn versioning_unsupported() -> DomainError {
    DomainError::Storage("optimistic concurrency is not supported by this repository".into())
}

fn check_expected(
    what: &str,
    current: RecordVersion,
    expected: RecordVersion,
) -> Result<(), DomainError> {
    if current == expected {
        Ok(())
    } else {
        Err(DomainError::ConcurrencyConflict(format!(
            "{what}: expected version {expected}, current is {current}"
        )))
    }
}

// ——————————————————————————————————————————————————————————————————————————
// Pure Domain Repository Traits (Dependency Inversion)
// ——————————————————————————————————————————————————————————————————————————

/// Pure domain repository managing order lifecycle and state retrieval.
pub trait OrderRepository: Send + Sync {
    /// Retrieve an order by its canonical client order ID.
    fn get_order(&self, id: &ClientOrderId) -> Result<Option<OrderRecord>, DomainError>;

    /// Save or update an order record idempotently.
    fn save_order(&self, record: &OrderRecord) -> Result<(), DomainError>;

    /// Current [`RecordVersion`] of an order (`0` when absent). Repositories
    /// without optimistic concurrency return `DomainError::Storage`.
    fn order_version(&self, _id: &ClientOrderId) -> Result<RecordVersion, DomainError> {
        Err(versioning_unsupported())
    }

    /// Save only if the stored version equals `expected_version`; returns the
    /// new version, or `DomainError::ConcurrencyConflict` leaving state
    /// untouched. Repositories without optimistic concurrency fail explicitly
    /// with `DomainError::Storage` (never silently degrade to a blind write).
    fn save_order_expecting(
        &self,
        _record: &OrderRecord,
        _expected_version: RecordVersion,
    ) -> Result<RecordVersion, DomainError> {
        Err(versioning_unsupported())
    }

    /// List all currently active (unfilled / partially filled) orders for a given algo ID.
    fn list_active_orders(&self, algo_id: &AlgoId) -> Result<Vec<OrderRecord>, DomainError>;
}

/// Pure domain repository managing trading accounts.
pub trait AccountRepository: Send + Sync {
    /// Retrieve an account by its canonical identifier.
    fn get_account(&self, id: &AccountId) -> Result<Option<AccountRecord>, DomainError>;

    /// Save or update an account record idempotently.
    fn save_account(&self, account: &AccountRecord) -> Result<(), DomainError>;

    /// Current [`RecordVersion`] of an account (`0` when absent).
    fn account_version(&self, _id: &AccountId) -> Result<RecordVersion, DomainError> {
        Err(versioning_unsupported())
    }

    /// Version-checked save; see [`OrderRepository::save_order_expecting`].
    fn save_account_expecting(
        &self,
        _account: &AccountRecord,
        _expected_version: RecordVersion,
    ) -> Result<RecordVersion, DomainError> {
        Err(versioning_unsupported())
    }

    /// List all registered trading accounts.
    fn list_accounts(&self) -> Result<Vec<AccountRecord>, DomainError>;
}

/// Pure domain repository managing multi-account FIFO tax-lot positions and
/// matching, delegating to the portfolio aggregate.
pub trait PositionRepository: Send + Sync {
    /// Retrieve all open positions for a given trading account.
    fn get_positions(&self, account_id: &AccountId) -> Result<Vec<PositionRecord>, DomainError>;

    /// Save a new cost-basis lot for an account.
    fn save_lot(&self, account_id: &AccountId, lot: &TaxLot) -> Result<(), DomainError>;

    /// Match an incoming fill report against open tax lots using strict FIFO
    /// matching, returning the per-lot realized details.
    ///
    /// The account ID is read from the fill report's `account_id` field.
    fn match_lots(&self, fill: &FillReport) -> Result<Vec<MatchedLot>, DomainError>;
}

/// Pure domain repository managing immutable double-entry ledger transactions and balances.
pub trait LedgerRepository: Send + Sync {
    /// Post a balanced journal transaction to the general ledger of `account`.
    fn post_entry(
        &self,
        account: &AccountId,
        tx: &Transaction,
    ) -> Result<TransactionId, DomainError>;

    /// Retrieve the current instantaneous balance of a ledger account code
    /// within one trading account (balances never leak across accounts).
    fn get_balance(&self, account: &AccountId, code: &AccountCode) -> Result<Money, DomainError>;
}

// ——————————————————————————————————————————————————————————————————————————
// In-Memory Reference / Mock Implementations
// ——————————————————————————————————————————————————————————————————————————

fn poisoned<T>(_: PoisonError<T>) -> DomainError {
    DomainError::Storage("in-memory repository lock poisoned".into())
}

fn read<T>(lock: &RwLock<T>) -> Result<RwLockReadGuard<'_, T>, DomainError> {
    lock.read().map_err(poisoned)
}

fn write<T>(lock: &RwLock<T>) -> Result<RwLockWriteGuard<'_, T>, DomainError> {
    lock.write().map_err(poisoned)
}

fn clone_locked<T: Clone>(lock: &RwLock<T>) -> RwLock<T> {
    RwLock::new(lock.read().unwrap_or_else(PoisonError::into_inner).clone())
}

// ——————————————————————————————————————————————————————————————————————————
// In-Memory Reference / Mock Implementations
// ——————————————————————————————————————————————————————————————————————————

/// Thread-safe in-memory order repository (interior `RwLock`; shareable as
/// `Arc<dyn OrderRepository>`) for pure domain simulation and tests.
#[derive(Debug, Default)]
pub struct InMemoryOrderRepository {
    inner: RwLock<OrderStore>,
}

#[derive(Debug, Clone, Default)]
struct OrderStore {
    orders: HashMap<ClientOrderId, OrderRecord>,
    versions: HashMap<ClientOrderId, RecordVersion>,
}

impl Clone for InMemoryOrderRepository {
    fn clone(&self) -> Self {
        Self {
            inner: clone_locked(&self.inner),
        }
    }
}

impl InMemoryOrderRepository {
    pub fn new() -> Self {
        Self::default()
    }
}

impl OrderStore {
    fn save(&mut self, record: &OrderRecord) {
        self.orders.insert(record.client_order_id, record.clone());
        *self.versions.entry(record.client_order_id).or_insert(0) += 1;
    }
}

impl OrderRepository for InMemoryOrderRepository {
    fn get_order(&self, id: &ClientOrderId) -> Result<Option<OrderRecord>, DomainError> {
        Ok(read(&self.inner)?.orders.get(id).cloned())
    }

    fn save_order(&self, record: &OrderRecord) -> Result<(), DomainError> {
        write(&self.inner)?.save(record);
        Ok(())
    }

    fn order_version(&self, id: &ClientOrderId) -> Result<RecordVersion, DomainError> {
        Ok(read(&self.inner)?.versions.get(id).copied().unwrap_or(0))
    }

    fn save_order_expecting(
        &self,
        record: &OrderRecord,
        expected_version: RecordVersion,
    ) -> Result<RecordVersion, DomainError> {
        let mut store = write(&self.inner)?;
        let current = store
            .versions
            .get(&record.client_order_id)
            .copied()
            .unwrap_or(0);
        check_expected(
            &format!("order {}", record.client_order_id),
            current,
            expected_version,
        )?;
        store.save(record);
        Ok(current + 1)
    }

    fn list_active_orders(&self, algo_id: &AlgoId) -> Result<Vec<OrderRecord>, DomainError> {
        let store = read(&self.inner)?;
        let mut active = Vec::new();
        for order in store.orders.values() {
            if order.is_active() && order.algo_id.as_ref() == Some(algo_id) {
                active.push(order.clone());
            }
        }
        active.sort_by_key(|a| a.created_at);
        Ok(active)
    }
}

/// In-memory account repository for simulation and tests (interior `RwLock`).
#[derive(Debug, Default)]
pub struct InMemoryAccountRepository {
    inner: RwLock<AccountStore>,
}

#[derive(Debug, Clone, Default)]
struct AccountStore {
    accounts: HashMap<AccountId, AccountRecord>,
    versions: HashMap<AccountId, RecordVersion>,
}

impl Clone for InMemoryAccountRepository {
    fn clone(&self) -> Self {
        Self {
            inner: clone_locked(&self.inner),
        }
    }
}

impl InMemoryAccountRepository {
    pub fn new() -> Self {
        Self::default()
    }
}

impl AccountStore {
    fn save(&mut self, account: &AccountRecord) {
        self.accounts
            .insert(account.account_id.clone(), account.clone());
        *self.versions.entry(account.account_id.clone()).or_insert(0) += 1;
    }
}

impl AccountRepository for InMemoryAccountRepository {
    fn get_account(&self, id: &AccountId) -> Result<Option<AccountRecord>, DomainError> {
        Ok(read(&self.inner)?.accounts.get(id).cloned())
    }

    fn save_account(&self, account: &AccountRecord) -> Result<(), DomainError> {
        write(&self.inner)?.save(account);
        Ok(())
    }

    fn account_version(&self, id: &AccountId) -> Result<RecordVersion, DomainError> {
        Ok(read(&self.inner)?.versions.get(id).copied().unwrap_or(0))
    }

    fn save_account_expecting(
        &self,
        account: &AccountRecord,
        expected_version: RecordVersion,
    ) -> Result<RecordVersion, DomainError> {
        let mut store = write(&self.inner)?;
        let current = store
            .versions
            .get(&account.account_id)
            .copied()
            .unwrap_or(0);
        check_expected(
            &format!("account {}", account.account_id),
            current,
            expected_version,
        )?;
        store.save(account);
        Ok(current + 1)
    }

    fn list_accounts(&self) -> Result<Vec<AccountRecord>, DomainError> {
        let mut list: Vec<_> = read(&self.inner)?.accounts.values().cloned().collect();
        list.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        Ok(list)
    }
}

/// In-memory position repository backed by the portfolio [`AccountState`]
/// aggregate: one state per trading account, with the FIFO tax-lot matching
/// delegated to the aggregate (one implementation, three callers).
#[derive(Debug, Default)]
pub struct InMemoryPositionRepository {
    accounts: RwLock<HashMap<AccountId, AccountState>>,
}

impl Clone for InMemoryPositionRepository {
    fn clone(&self) -> Self {
        Self {
            accounts: clone_locked(&self.accounts),
        }
    }
}

impl InMemoryPositionRepository {
    pub fn new() -> Self {
        Self::default()
    }

    /// Project the read-side [`PositionRecord`]s of an account from its
    /// underlying aggregate: one record per held position, carrying only the
    /// aggregate's *open* (non-exhausted) lots.
    fn project(&self, account_id: &AccountId, state: &AccountState) -> Vec<PositionRecord> {
        state
            .positions
            .iter()
            .map(|pos| PositionRecord {
                account_id: account_id.clone(),
                instrument: pos.instrument.clone(),
                side: pos.side,
                quantity: pos.quantity,
                avg_price: pos.entry_price,
                realized_pnl: pos.realized_pnl,
                unrealized_pnl: Money::inr(Decimal::ZERO),
                lots: state
                    .lots
                    .iter()
                    .filter(|l| l.instrument == pos.instrument && !l.is_exhausted())
                    .cloned()
                    .collect(),
                updated_at: pos.updated_at,
            })
            .collect()
    }
}

fn new_state() -> AccountState {
    AccountState::new(Currency::Inr, vec![])
}

impl PositionRepository for InMemoryPositionRepository {
    fn get_positions(&self, account_id: &AccountId) -> Result<Vec<PositionRecord>, DomainError> {
        let guard = read(&self.accounts)?;
        let state = guard.get(account_id).cloned().unwrap_or_else(new_state);
        Ok(self.project(account_id, &state))
    }

    fn save_lot(&self, account_id: &AccountId, lot: &TaxLot) -> Result<(), DomainError> {
        write(&self.accounts)?
            .entry(account_id.clone())
            .or_insert_with(new_state)
            .record_lot(lot);
        Ok(())
    }

    fn match_lots(&self, fill: &FillReport) -> Result<Vec<MatchedLot>, DomainError> {
        // Get account_id from fill report
        let account_id =
            fill.account_id
                .as_deref()
                .map(AccountId::new)
                .ok_or(DomainError::Validation(
                    "FillReport missing account_id - cannot match lots".to_string(),
                ))?;
        // The aggregate owns the matching rule; the repository only adapts the
        // canonical core FillReport into the portfolio matching input.
        let lot_fill = LotFill {
            instrument: fill.instrument.clone(),
            side: fill.side,
            price: fill.price,
            quantity: fill.quantity,
            timestamp: fill.timestamp,
        };
        Ok(write(&self.accounts)?
            .entry(account_id)
            .or_insert_with(new_state)
            .match_lots(&lot_fill))
    }
}

/// In-memory general ledger repository tracking double-entry transactions and
/// balances, scoped per trading account (interior `RwLock`).
#[derive(Debug, Default)]
pub struct InMemoryLedgerRepository {
    inner: RwLock<LedgerStore>,
    base_currency: Currency,
}

#[derive(Debug, Clone, Default)]
struct LedgerStore {
    transactions: Vec<(AccountId, Transaction)>,
    balances: BTreeMap<(AccountId, AccountCode), Decimal>,
}

impl Clone for InMemoryLedgerRepository {
    fn clone(&self) -> Self {
        Self {
            inner: clone_locked(&self.inner),
            base_currency: self.base_currency,
        }
    }
}

impl InMemoryLedgerRepository {
    pub fn new(base_currency: Currency) -> Self {
        Self {
            inner: RwLock::new(LedgerStore::default()),
            base_currency,
        }
    }
}

impl LedgerRepository for InMemoryLedgerRepository {
    fn post_entry(
        &self,
        account: &AccountId,
        tx: &Transaction,
    ) -> Result<TransactionId, DomainError> {
        if tx.currency() != self.base_currency {
            return Err(DomainError::Validation(format!(
                "transaction currency {:?} differs from ledger base currency {:?}",
                tx.currency(),
                self.base_currency
            )));
        }

        let mut store = write(&self.inner)?;
        for (code, amount) in tx.debits() {
            *store
                .balances
                .entry((account.clone(), code.clone()))
                .or_default() += *amount;
        }
        for (code, amount) in tx.credits() {
            *store
                .balances
                .entry((account.clone(), code.clone()))
                .or_default() -= *amount;
        }
        store.transactions.push((account.clone(), tx.clone()));
        Ok(TransactionId::new(tx.id()))
    }

    fn get_balance(&self, account: &AccountId, code: &AccountCode) -> Result<Money, DomainError> {
        let bal = read(&self.inner)?
            .balances
            .get(&(account.clone(), code.clone()))
            .copied()
            .unwrap_or(Decimal::ZERO);
        Ok(Money::new(bal, self.base_currency))
    }
}
