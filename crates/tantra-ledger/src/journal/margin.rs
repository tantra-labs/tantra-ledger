//! Margin blocks, pledged collateral and MTF funding (gap 0033 item 1).
//!
//! Margin blocks and MTF are journal postings on [`DoubleEntryLedger`]; the
//! open-block map is derived from the journal inside `post`, so snapshots and
//! event-log replay restore it without a schema change. Pledged collateral is
//! a value object ([`CollateralBook`]): pledged shares stay in holdings.

use super::{AccountCode, DoubleEntryLedger, LedgerError, Transaction};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};
use tantra_core::{Currency, InstrumentId, MarginBreakdown, Money, Price, Quantity};

/// Default cap on simultaneously open margin blocks when the ledger has no
/// `max_transactions` cap.
pub const MAX_OPEN_MARGIN_BLOCKS: usize = 10_000;

const BLOCK_PREFIX: &str = "margin-block:";
const RELEASE_PREFIX: &str = "margin-release:";

fn round_paise(d: Decimal) -> Decimal {
    d.round_dp(2)
}

type Legs = Vec<(AccountCode, Money)>;

fn legs(debit: &str, credit: &str, amount: Money) -> (Legs, Legs) {
    (
        vec![(AccountCode::new(debit), amount)],
        vec![(AccountCode::new(credit), amount)],
    )
}

impl DoubleEntryLedger {
    fn money(&self, amount: Decimal) -> Money {
        Money::new(amount, self.currency)
    }

    /// Maintain `margin_blocks` from a just-validated block/release posting.
    pub(super) fn track_margin_block(&mut self, tx: &Transaction) {
        let acct = AccountCode::new(AccountCode::ASSETS_MARGIN_BLOCKED);
        if let Some(id) = tx.id.strip_prefix(BLOCK_PREFIX)
            && let Some(amount) = tx.debits.get(&acct)
        {
            self.margin_blocks
                .insert(id.to_string(), Money::new(*amount, tx.currency));
        } else if let Some(id) = tx.id.strip_prefix(RELEASE_PREFIX)
            && tx.credits.contains_key(&acct)
        {
            self.margin_blocks.remove(id);
        }
    }

    /// Unique transaction id derived from the log length (deterministic, replayable).
    fn next_tx_id(&self, prefix: &str) -> String {
        let mut n = self.transactions.len() + 1;
        loop {
            let id = format!("{prefix}-{n}");
            if !self.posted_ids.contains(&id) {
                return id;
            }
            n += 1;
        }
    }

    pub(super) fn blocked_margin_amount(&self) -> Decimal {
        self.net_debit_balance(&AccountCode::new(AccountCode::ASSETS_MARGIN_BLOCKED))
    }

    pub(super) fn mtf_outstanding_amount(&self) -> Decimal {
        self.natural_balance(&AccountCode::new(AccountCode::LIABILITIES_MTF_PAYABLE))
    }

    pub(super) fn mtf_interest_amount(&self) -> Decimal {
        self.net_debit_balance(&AccountCode::new(AccountCode::EXPENSES_MTF_INTEREST))
    }

    /// Block `margin.final_required` from cash into the margin account.
    ///
    /// # Errors
    /// `InvalidAmount` (non-positive / wrong currency), `DuplicateMarginBlock`,
    /// `CapacityExceeded` (too many open blocks), `InsufficientCash`.
    pub fn block_margin(
        &mut self,
        block_id: &str,
        margin: &MarginBreakdown,
        ts: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        let amount = margin.final_required;
        if block_id.trim().is_empty()
            || amount.amount() <= Decimal::ZERO
            || amount.currency() != self.currency
        {
            return Err(LedgerError::InvalidAmount);
        }
        if self.margin_blocks.contains_key(block_id) {
            return Err(LedgerError::DuplicateMarginBlock(block_id.to_string()));
        }
        let limit = self.max_transactions.unwrap_or(MAX_OPEN_MARGIN_BLOCKS);
        if self.margin_blocks.len() >= limit {
            return Err(LedgerError::CapacityExceeded { limit });
        }
        let available = self.cash_balance();
        if available < amount.amount() {
            return Err(LedgerError::InsufficientCash {
                required: amount.amount(),
                available,
            });
        }
        let (d, c) = legs(
            AccountCode::ASSETS_MARGIN_BLOCKED,
            AccountCode::CASH_AT_BROKER,
            amount,
        );
        let tx = Transaction::try_from_money_legs(
            format!("{BLOCK_PREFIX}{block_id}"),
            ts,
            d,
            c,
            format!("Margin block {block_id}"),
        )?;
        self.post(tx)
    }

    /// Release a block, returning exactly the blocked amount to cash.
    ///
    /// # Errors
    /// `UnknownMarginBlock`, or posting errors.
    pub fn release_margin(&mut self, block_id: &str, ts: DateTime<Utc>) -> Result<(), LedgerError> {
        let amount = *self
            .margin_blocks
            .get(block_id)
            .ok_or_else(|| LedgerError::UnknownMarginBlock(block_id.to_string()))?;
        let (d, c) = legs(
            AccountCode::CASH_AT_BROKER,
            AccountCode::ASSETS_MARGIN_BLOCKED,
            amount,
        );
        let tx = Transaction::try_from_money_legs(
            format!("{RELEASE_PREFIX}{block_id}"),
            ts,
            d,
            c,
            format!("Margin release {block_id}"),
        )?;
        self.post(tx)
    }

    /// Open margin blocks by id.
    #[must_use]
    pub fn margin_blocks(&self) -> &BTreeMap<String, Money> {
        &self.margin_blocks
    }

    /// Total currently blocked margin.
    #[must_use]
    pub fn blocked_margin(&self) -> Money {
        self.money(self.blocked_margin_amount())
    }

    /// Cash available for new orders (blocks have already left cash at broker).
    #[must_use]
    pub fn free_cash(&self) -> Money {
        self.money(self.cash_balance())
    }

    /// Record MTF funding received from the broker (Dr cash / Cr MTF payable).
    ///
    /// # Errors
    /// `InvalidAmount` for non-positive or foreign-currency principal.
    pub fn record_mtf_funding(
        &mut self,
        principal: Money,
        ts: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        let (d, c) = legs(
            AccountCode::CASH_AT_BROKER,
            AccountCode::LIABILITIES_MTF_PAYABLE,
            principal,
        );
        let tx = Transaction::try_from_money_legs(
            self.next_tx_id("mtf-funding"),
            ts,
            d,
            c,
            "MTF funding",
        )?;
        self.post(tx)
    }

    /// Accrue `outstanding * annual_rate * days / 365` (rounded to paise) onto
    /// the MTF payable. Zero outstanding or zero interest posts nothing.
    ///
    /// # Errors
    /// `InvalidRatio` for a negative rate; posting errors.
    pub fn accrue_mtf_interest(
        &mut self,
        annual_rate: Decimal,
        days: u32,
        ts: DateTime<Utc>,
    ) -> Result<Money, LedgerError> {
        if annual_rate < Decimal::ZERO {
            return Err(LedgerError::InvalidRatio);
        }
        let outstanding = self.mtf_outstanding_amount();
        let interest = outstanding
            .checked_mul(annual_rate)
            .and_then(|v| v.checked_mul(Decimal::from(days)))
            .ok_or(LedgerError::InvalidAmount)?
            / Decimal::from(365u32);
        let interest = self.money(round_paise(interest));
        if interest.amount() <= Decimal::ZERO {
            return Ok(self.money(Decimal::ZERO));
        }
        let (d, c) = legs(
            AccountCode::EXPENSES_MTF_INTEREST,
            AccountCode::LIABILITIES_MTF_PAYABLE,
            interest,
        );
        let tx = Transaction::try_from_money_legs(
            self.next_tx_id("mtf-interest"),
            ts,
            d,
            c,
            "MTF interest accrual",
        )?;
        self.post(tx)?;
        Ok(interest)
    }

    /// Repay MTF funding (Dr MTF payable / Cr cash).
    ///
    /// # Errors
    /// `ExceedsMtfOutstanding`, `InsufficientCash`, `InvalidAmount`.
    pub fn repay_mtf(&mut self, amount: Money, ts: DateTime<Utc>) -> Result<(), LedgerError> {
        if amount.amount() <= Decimal::ZERO || amount.currency() != self.currency {
            return Err(LedgerError::InvalidAmount);
        }
        let outstanding = self.mtf_outstanding_amount();
        if amount.amount() > outstanding {
            return Err(LedgerError::ExceedsMtfOutstanding { outstanding });
        }
        let available = self.cash_balance();
        if amount.amount() > available {
            return Err(LedgerError::InsufficientCash {
                required: amount.amount(),
                available,
            });
        }
        let (d, c) = legs(
            AccountCode::LIABILITIES_MTF_PAYABLE,
            AccountCode::CASH_AT_BROKER,
            amount,
        );
        let tx = Transaction::try_from_money_legs(
            self.next_tx_id("mtf-repay"),
            ts,
            d,
            c,
            "MTF repayment",
        )?;
        self.post(tx)
    }

    /// Outstanding MTF funding (principal plus accrued interest).
    #[must_use]
    pub fn mtf_outstanding(&self) -> Money {
        self.money(self.mtf_outstanding_amount())
    }
}

/// One pledged position: quantity and the haircut applied to its mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Pledge {
    /// Pledged quantity (positive).
    pub quantity: Quantity,
    /// Haircut fraction in `0..=1`.
    pub haircut: Decimal,
}

/// Pledged-collateral book (value object; shares stay in holdings).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CollateralBook {
    #[serde(with = "pledge_entries")]
    pledges: BTreeMap<InstrumentId, Pledge>,
    #[serde(default)]
    currency: Currency,
}

impl Default for CollateralBook {
    fn default() -> Self {
        Self::new()
    }
}

/// `InstrumentId` is a struct, so JSON maps cannot key on it: encode as entries.
mod pledge_entries {
    use super::{InstrumentId, Pledge};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<InstrumentId, Pledge>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        map.iter().collect::<Vec<_>>().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<InstrumentId, Pledge>, D::Error> {
        Ok(Vec::<(InstrumentId, Pledge)>::deserialize(d)?
            .into_iter()
            .collect())
    }
}

impl CollateralBook {
    /// Empty INR book.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pledges: BTreeMap::new(),
            currency: Currency::Inr,
        }
    }

    /// Set the valuation currency (builder).
    #[must_use]
    pub fn with_currency(mut self, currency: Currency) -> Self {
        self.currency = currency;
        self
    }

    /// Pledged positions.
    #[must_use]
    pub fn pledges(&self) -> &BTreeMap<InstrumentId, Pledge> {
        &self.pledges
    }

    /// Pledge `quantity` more of `instrument`; `haircut` (0..=1) replaces any prior haircut.
    ///
    /// # Errors
    /// `InvalidAmount` for non-positive quantity, `InvalidRatio` for a bad haircut.
    pub fn pledge(
        &mut self,
        instrument: InstrumentId,
        quantity: Quantity,
        haircut: Decimal,
    ) -> Result<(), LedgerError> {
        if quantity.value() <= Decimal::ZERO {
            return Err(LedgerError::InvalidAmount);
        }
        if haircut < Decimal::ZERO || haircut > Decimal::ONE {
            return Err(LedgerError::InvalidRatio);
        }
        let entry = self.pledges.entry(instrument).or_insert(Pledge {
            quantity: Quantity::new(Decimal::ZERO),
            haircut,
        });
        let total = entry
            .quantity
            .value()
            .checked_add(quantity.value())
            .ok_or(LedgerError::InvalidAmount)?;
        entry.quantity = Quantity::new(total);
        entry.haircut = haircut;
        Ok(())
    }

    /// Release `quantity` of a pledge.
    ///
    /// # Errors
    /// `InvalidAmount` for non-positive quantity, `ExceedsPledged` beyond what is pledged.
    pub fn unpledge(
        &mut self,
        instrument: &InstrumentId,
        quantity: Quantity,
    ) -> Result<(), LedgerError> {
        if quantity.value() <= Decimal::ZERO {
            return Err(LedgerError::InvalidAmount);
        }
        let pledged = self
            .pledges
            .get(instrument)
            .map(|p| p.quantity.value())
            .unwrap_or(Decimal::ZERO);
        if quantity.value() > pledged {
            return Err(LedgerError::ExceedsPledged(instrument.to_string()));
        }
        let remaining = pledged - quantity.value();
        if remaining.is_zero() {
            self.pledges.remove(instrument);
        } else if let Some(p) = self.pledges.get_mut(instrument) {
            p.quantity = Quantity::new(remaining);
        }
        Ok(())
    }

    /// Haircut collateral value: sum of `qty * mark * (1 - haircut)`, paise-rounded.
    ///
    /// # Errors
    /// `MissingMark` when a pledged instrument has no mark.
    pub fn collateral_value(
        &self,
        marks: &HashMap<InstrumentId, Price>,
    ) -> Result<Money, LedgerError> {
        let mut total = Decimal::ZERO;
        for (instrument, pledge) in &self.pledges {
            let mark = marks
                .get(instrument)
                .ok_or_else(|| LedgerError::MissingMark(instrument.to_string()))?;
            let value = pledge
                .quantity
                .value()
                .checked_mul(mark.value())
                .and_then(|v| v.checked_mul(Decimal::ONE - pledge.haircut))
                .ok_or(LedgerError::InvalidAmount)?;
            total = total.checked_add(value).ok_or(LedgerError::InvalidAmount)?;
        }
        Ok(Money::new(round_paise(total), self.currency))
    }

    /// Usable margin: cash plus collateral, with collateral counted only up to
    /// `cash * (1 - r) / r` for a minimum cash ratio `r` in `(0, 1]`
    /// (SEBI 50:50 is `r = 0.5`, so collateral counts up to the cash amount).
    ///
    /// # Errors
    /// `InvalidRatio`, `InvalidAmount` (currency mismatch), `MissingMark`.
    pub fn usable_margin(
        &self,
        cash: Money,
        marks: &HashMap<InstrumentId, Price>,
        min_cash_ratio: Decimal,
    ) -> Result<Money, LedgerError> {
        if min_cash_ratio <= Decimal::ZERO || min_cash_ratio > Decimal::ONE {
            return Err(LedgerError::InvalidRatio);
        }
        if cash.currency() != self.currency {
            return Err(LedgerError::InvalidAmount);
        }
        let collateral = self.collateral_value(marks)?.amount();
        let positive_cash = cash.amount().max(Decimal::ZERO);
        let cap = positive_cash
            .checked_mul(Decimal::ONE - min_cash_ratio)
            .ok_or(LedgerError::InvalidAmount)?
            / min_cash_ratio;
        let counted = collateral.min(cap);
        Ok(Money::new(cash.amount() + counted, self.currency))
    }
}
