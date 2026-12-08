//! Phase 1 — in-memory journal store: accounts, trade annotations, and
//! day-keyed notes. Pure, deterministic, zero-I/O.

use std::collections::HashMap;

use chrono::NaiveDate;

use super::model::{
    AccountProvenance, ClosedTrade, JournalAccount, JournalAccountId, JournalNote, PnlConvention,
    TradeAnnotation,
};
use super::{Currency, Money};

/// Errors returned by the journal store.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("journal account not found: {0}")]
    AccountNotFound(JournalAccountId),
    #[error("journal account already exists: {0}")]
    AccountAlreadyExists(JournalAccountId),
    #[error("trade annotation not found: {0}")]
    AnnotationNotFound(String),
    /// A configured [`StoreLimits`] cap was reached (fail closed, gap 0022).
    #[error("journal store capacity exceeded for {collection} (limit {limit})")]
    CapacityExceeded {
        collection: &'static str,
        limit: usize,
    },
}

/// Optional per-collection caps. `None` (the default) means unbounded, which
/// preserves the legacy behaviour; set limits for long-running processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoreLimits {
    pub max_accounts: Option<usize>,
    pub max_annotations: Option<usize>,
    pub max_notes: Option<usize>,
    pub max_closed_trades: Option<usize>,
}

impl StoreLimits {
    /// No caps (same as `Default`).
    pub const fn unbounded() -> Self {
        Self {
            max_accounts: None,
            max_annotations: None,
            max_notes: None,
            max_closed_trades: None,
        }
    }
}

fn check_cap(
    cap: Option<usize>,
    len: usize,
    is_new: bool,
    collection: &'static str,
) -> Result<(), StoreError> {
    match cap {
        Some(limit) if is_new && len >= limit => {
            Err(StoreError::CapacityExceeded { collection, limit })
        }
        _ => Ok(()),
    }
}

/// The journal store: the in-memory collection of journal accounts, their
/// trade annotations, and day-keyed notes. All operations are pure and
/// deterministic.
#[derive(Debug, Clone, Default)]
pub struct JournalStore {
    /// Journal accounts by id.
    accounts: HashMap<JournalAccountId, JournalAccount>,
    /// Trade annotations keyed by trade/lot id.
    annotations: HashMap<String, TradeAnnotation>,
    /// Day-keyed notes: (account_id, day) -> note text.
    notes: HashMap<(JournalAccountId, NaiveDate), String>,
    /// Closed trades keyed by trade/lot id.
    closed_trades: HashMap<String, ClosedTrade>,
    limits: StoreLimits,
    rejected_closed_trades: usize,
}

impl JournalStore {
    /// Create an empty journal store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an empty store enforcing `limits`. Inserting a new key into a
    /// full collection fails with [`StoreError::CapacityExceeded`]; replacing
    /// an existing key is always allowed. Nothing is evicted implicitly; use
    /// the `archive_*` methods to roll terminal data out.
    pub fn with_limits(limits: StoreLimits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    /// Configured limits.
    pub fn limits(&self) -> StoreLimits {
        self.limits
    }

    /// Count of closed trades rejected by the infallible
    /// [`Self::set_closed_trade`] because the cap was reached.
    pub fn rejected_closed_trades(&self) -> usize {
        self.rejected_closed_trades
    }

    /// Returns the number of journal accounts.
    pub fn account_count(&self) -> usize {
        self.accounts.len()
    }

    /// Returns the number of trade annotations.
    pub fn annotation_count(&self) -> usize {
        self.annotations.len()
    }

    /// Returns the number of closed trades.
    pub fn closed_trade_count(&self) -> usize {
        self.closed_trades.len()
    }

    /// Returns the number of day-keyed notes.
    pub fn note_count(&self) -> usize {
        self.notes.len()
    }

    /// List all journal accounts (sorted by id for determinism).
    pub fn accounts(&self) -> Vec<&JournalAccount> {
        let mut accs: Vec<&JournalAccount> = self.accounts.values().collect();
        accs.sort_by_key(|a| a.id.as_str());
        accs
    }

    /// Get a journal account by id.
    pub fn account(&self, id: &JournalAccountId) -> Option<&JournalAccount> {
        self.accounts.get(id)
    }

    /// Create a journal account. Fails if an account with the same id exists.
    pub fn create_account(
        &mut self,
        id: JournalAccountId,
        display_name: impl Into<String>,
        provenance: AccountProvenance,
        currency: Currency,
    ) -> Result<JournalAccount, StoreError> {
        if self.accounts.contains_key(&id) {
            return Err(StoreError::AccountAlreadyExists(id));
        }
        check_cap(
            self.limits.max_accounts,
            self.accounts.len(),
            true,
            "accounts",
        )?;
        let account = JournalAccount::new(id.clone(), display_name, provenance, currency);
        self.accounts.insert(id.clone(), account.clone());
        Ok(account)
    }

    /// Create a journal account with a starting balance.
    pub fn create_account_with_balance(
        &mut self,
        id: JournalAccountId,
        display_name: impl Into<String>,
        provenance: AccountProvenance,
        currency: Currency,
        starting_balance: Money,
    ) -> Result<JournalAccount, StoreError> {
        let mut account = self.create_account(id.clone(), display_name, provenance, currency)?;
        account.starting_balance = Some(starting_balance);
        self.accounts.insert(id.clone(), account.clone());
        Ok(account)
    }

    /// Attach (or replace) a trade annotation keyed by trade/lot id. The
    /// account must exist.
    pub fn set_annotation(
        &mut self,
        trade_id: impl Into<String>,
        annotation: TradeAnnotation,
    ) -> Result<(), StoreError> {
        let trade_id = trade_id.into();
        check_cap(
            self.limits.max_annotations,
            self.annotations.len(),
            !self.annotations.contains_key(&trade_id),
            "annotations",
        )?;
        // Annotation attaches to a closed trade; the trade is expected to be
        // known to the store's account set via the metrics input. We do not
        // require a separate trade registry here — annotations are keyed by
        // trade id and validated at metric-computation time.
        self.annotations.insert(trade_id, annotation);
        Ok(())
    }

    /// Get a trade annotation by trade/lot id.
    pub fn annotation(&self, trade_id: &str) -> Option<&TradeAnnotation> {
        self.annotations.get(trade_id)
    }

    /// Remove a trade annotation by trade/lot id.
    pub fn remove_annotation(&mut self, trade_id: &str) -> Option<TradeAnnotation> {
        self.annotations.remove(trade_id)
    }

    /// Record (or replace) a closed trade, failing closed at the cap.
    pub fn try_set_closed_trade(&mut self, trade: ClosedTrade) -> Result<(), StoreError> {
        check_cap(
            self.limits.max_closed_trades,
            self.closed_trades.len(),
            !self.closed_trades.contains_key(&trade.trade_id),
            "closed_trades",
        )?;
        self.closed_trades.insert(trade.trade_id.clone(), trade);
        Ok(())
    }

    /// Record (or replace) a closed trade. Infallible legacy form: at a
    /// configured cap the trade is rejected and counted in
    /// [`Self::rejected_closed_trades`]; prefer [`Self::try_set_closed_trade`].
    pub fn set_closed_trade(&mut self, trade: ClosedTrade) {
        if self.try_set_closed_trade(trade).is_err() {
            self.rejected_closed_trades += 1;
        }
    }

    /// Remove and return closed trades with `exit_date < before` (sorted by
    /// exit date, id) for the persistence layer.
    pub fn archive_closed_trades_before(&mut self, before: NaiveDate) -> Vec<ClosedTrade> {
        let ids: Vec<String> = self
            .closed_trades
            .values()
            .filter(|t| t.exit_date < before)
            .map(|t| t.trade_id.clone())
            .collect();
        let mut out: Vec<ClosedTrade> = ids
            .iter()
            .filter_map(|id| self.closed_trades.remove(id))
            .collect();
        out.sort_by(|a, b| (a.exit_date, &a.trade_id).cmp(&(b.exit_date, &b.trade_id)));
        out
    }

    /// Remove and return notes with `day < before` (sorted by day, account).
    pub fn archive_notes_before(&mut self, before: NaiveDate) -> Vec<JournalNote> {
        let keys: Vec<(JournalAccountId, NaiveDate)> = self
            .notes
            .keys()
            .filter(|(_, d)| *d < before)
            .cloned()
            .collect();
        let mut out: Vec<JournalNote> = keys
            .into_iter()
            .filter_map(|k| {
                let text = self.notes.remove(&k)?;
                Some(JournalNote::new(k.0, k.1, text))
            })
            .collect();
        out.sort_by(|a, b| (a.day, a.account_id.as_str()).cmp(&(b.day, b.account_id.as_str())));
        out
    }

    /// Get a closed trade by trade/lot id.
    pub fn closed_trade(&self, trade_id: &str) -> Option<&ClosedTrade> {
        self.closed_trades.get(trade_id)
    }

    /// List all closed trades, sorted by exit date ascending then trade id.
    pub fn closed_trades(&self) -> Vec<&ClosedTrade> {
        let mut trades: Vec<&ClosedTrade> = self.closed_trades.values().collect();
        trades.sort_by_key(|t| (t.exit_date, t.trade_id.as_str()));
        trades
    }

    /// List closed trades whose exit date falls within `[from, to]` inclusive.
    pub fn closed_trades_in_range(
        &self,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> Vec<&ClosedTrade> {
        let mut trades: Vec<&ClosedTrade> = self.closed_trades.values().collect();
        trades.retain(|t| {
            if let Some(f) = from
                && t.exit_date < f
            {
                return false;
            }
            if let Some(t_) = to
                && t.exit_date > t_
            {
                return false;
            }
            true
        });
        trades.sort_by_key(|t| (t.exit_date, t.trade_id.as_str()));
        trades
    }

    /// Upsert a day-keyed journal note for an account. The account must exist.
    pub fn set_note(
        &mut self,
        account_id: &JournalAccountId,
        day: NaiveDate,
        text: impl Into<String>,
    ) -> Result<(), StoreError> {
        if !self.accounts.contains_key(account_id) {
            return Err(StoreError::AccountNotFound(account_id.clone()));
        }
        check_cap(
            self.limits.max_notes,
            self.notes.len(),
            !self.notes.contains_key(&(account_id.clone(), day)),
            "notes",
        )?;
        self.notes.insert((account_id.clone(), day), text.into());
        Ok(())
    }

    /// Get a day-keyed note for an account.
    pub fn note(&self, account_id: &JournalAccountId, day: NaiveDate) -> Option<String> {
        self.notes.get(&(account_id.clone(), day)).cloned()
    }

    /// Remove a day-keyed note.
    pub fn remove_note(&mut self, account_id: &JournalAccountId, day: NaiveDate) -> Option<String> {
        self.notes.remove(&(account_id.clone(), day))
    }

    /// List all notes for an account, sorted by day.
    pub fn notes_for_account(&self, account_id: &JournalAccountId) -> Vec<JournalNote> {
        let mut notes: Vec<JournalNote> = self
            .notes
            .iter()
            .filter_map(|((aid, day), text)| {
                if aid == account_id {
                    Some(JournalNote::new(aid.clone(), *day, text.clone()))
                } else {
                    None
                }
            })
            .collect();
        notes.sort_by_key(|n| n.day);
        notes
    }

    /// Set the PnL convention on an existing account.
    pub fn set_pnl_convention(
        &mut self,
        id: &JournalAccountId,
        convention: PnlConvention,
    ) -> Result<(), StoreError> {
        match self.accounts.get_mut(id) {
            Some(account) => {
                account.pnl_convention = convention;
                Ok(())
            }
            None => Err(StoreError::AccountNotFound(id.clone())),
        }
    }

    /// Check whether a `PnlConvention` is supported in v1 (only `Fifo`).
    pub fn is_supported_convention(convention: PnlConvention) -> bool {
        matches!(convention, PnlConvention::Fifo)
    }
}
