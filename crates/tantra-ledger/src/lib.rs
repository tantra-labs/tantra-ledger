//! # व्यापार・खातावही وأदार tantra-ledger
//!
//! Pure Domain Heart of the Tantra quantitative trading ecosystem (Tier 1B).
//! Subsystems:
//! - [`oms`]: synchronous order management state machine, bracket orders, and trade manager
//! - [`portfolio`]: FIFO tax-lot portfolio valuation and T+1 settlement
//! - [`journal`] (also re-exported as [`ledger`]): double-entry general ledger and canonical
//!   `Decimal` Indian statutory tax & segment fee tables
//! - [`allocation`]: mean-variance, risk-parity, HRP, Black-Litterman, and multi-period optimizers
//! - [`performance`]: trade annotations, performance metrics, edge score, XIRR/TWRR, and calendars
//! - [`repository`]: pure domain repository traits and in-memory reference implementations
//! - [`sizing`]: dynamic risk-budgeted position sizing service hook
//!
//! Architectural invariants (Tier 1B, ADR 0032):
//! - Pure zero-I/O: no sockets, no filesystem I/O, no database drivers.
//! - Zero floats: exact 128-bit decimal arithmetic (`rust_decimal::Decimal`).
//! - Temporal determinism: all calculations receive explicit `DateTime<Utc>`;
//!   the domain never mints a timestamp or a UUID.
//! - Strict Dependency Inversion: the domain layer owns repository traits;
//!   infrastructure implements them.

pub mod allocation;
pub mod capital_gains;
pub mod journal;
pub mod oms;
pub mod performance;
pub mod portfolio;
pub mod repository;
pub mod sizing;

pub use journal as ledger;

pub use repository::{
    AccountCode, AccountRecord, AccountRepository, DomainError, InMemoryAccountRepository,
    InMemoryLedgerRepository, InMemoryOrderRepository, InMemoryPositionRepository,
    LedgerRepository, OrderRecord, OrderRepository, PositionRecord, PositionRepository,
    PostingSide, RecordVersion,
};
pub use sizing::{Portfolio, evaluate_risk_budget, evaluate_risk_budget_marked};

// Canonical vocabulary, re-exported so downstream gates import only this crate.
pub use journal::Transaction as LedgerTransaction;
pub use journal::{CollateralBook, DoubleEntryLedger, LedgerError, Pledge, Transaction};
pub use portfolio::{CorporateActionExt, MatchedLot, TaxLot};
pub use tantra_core::{AccountId, AlgoId, ClientOrderId, FillReport, TransactionId};
