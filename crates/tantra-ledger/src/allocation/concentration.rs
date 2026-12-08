//! Portfolio concentration analytics and trade-impact deltas (tantra-ledger
//! gap 0023 / plan 0007).
//!
//! This is the canonical Rust home for the Euler risk-share, HHI and
//! effective-N math, so `tantra-ui-web/src/lib/portfolio-risk-math.ts`
//! (`effectiveHoldingsCount`, `computeComponentRiskShares`) can be retired
//! (tantra-ui-web gap 0090). Everything is exact `Decimal`, pure, and free of
//! I/O and clock queries.
//!
//! * [`compute_concentration_snapshot`] summarizes a valued book: weights
//!   (over invested value), HHI, effective N, sector / underlying weights and
//!   optional Euler risk shares.
//! * [`compute_signed_concentration_snapshot`], [`apply_trades_signed`] and
//!   [`compute_signed_impact_delta`] are the opt-in signed (short / margin)
//!   variants over gross exposure (gap 0025).
//! * [`apply_trades`] moves a book through proposed trades at their prices
//!   (fees excluded; total equity is conserved).
//! * [`compute_impact_delta`] compares before / after snapshots and builds the
//!   wire-level [`PortfolioImpactDelta`], including marginal correlations of
//!   the traded names and single-point accumulation flags.

use rust_decimal::Decimal;
use rust_decimal::MathematicalOps;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use tantra_core::{Currency, OrderSide, Sector};

use tantra_research::{
    AccumulationFlag, AccumulationKind, InstrumentWeight, MarginalCorrelation,
    PortfolioImpactDelta, PortfolioImpactDeltaParts, SectorWeight,
};

use super::{AllocationError, InstrumentId, Money, Price, Quantity};

/// Covariance matrix keyed by instrument (same shape as
/// [`crate::portfolio::PortfolioState::covariance`]).
pub type Covariance = BTreeMap<InstrumentId, BTreeMap<InstrumentId, Decimal>>;

/// Static grouping metadata for an instrument.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InstrumentClassification {
    /// Sector, when known.
    pub sector: Option<Sector>,
    /// Underlying (e.g. index / stock a derivative references), when known.
    pub underlying: Option<String>,
}

/// Market-value view of a held book: per-instrument market value (>= 0) plus
/// free cash, in a single currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookValuation {
    /// Market value per held instrument.
    pub positions: BTreeMap<InstrumentId, Money>,
    /// Free cash.
    pub cash: Money,
}

/// A proposed trade, priced by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedTrade {
    /// Traded instrument.
    pub instrument: InstrumentId,
    /// Buy or sell.
    pub side: OrderSide,
    /// Traded quantity.
    pub quantity: Quantity,
    /// Execution price assumption.
    pub price: Price,
}

/// Concentration limits used to raise accumulation flags (fractions in `[0,1]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcentrationLimits {
    /// Maximum weight of a single name.
    pub max_single_name: Decimal,
    /// Maximum weight of a sector.
    pub max_sector: Decimal,
    /// Maximum weight of one underlying, when enforced.
    pub max_underlying: Option<Decimal>,
}

/// Concentration summary of a valued book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcentrationSnapshot {
    /// Positions plus cash.
    pub total_equity: Money,
    /// Sum of position values.
    pub invested: Money,
    /// `value / invested` per instrument (empty when nothing is invested;
    /// zero-value positions omitted).
    pub weights: BTreeMap<InstrumentId, Decimal>,
    /// `Σ w²` (0 when empty).
    pub hhi: Decimal,
    /// `1 / HHI` (0 when HHI is 0).
    pub effective_n: Decimal,
    /// Largest single weight.
    pub max_single_weight: Decimal,
    /// Sector weights sorted by sector; unclassified instruments omitted.
    pub sector_weights: Vec<SectorWeight>,
    /// Weight per underlying; unclassified instruments omitted.
    pub underlying_weights: BTreeMap<String, Decimal>,
    /// Euler risk shares when a covariance was supplied.
    pub risk_shares: Option<BTreeMap<InstrumentId, Decimal>>,
}

/// Before / after concentration with the wire-level delta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcentrationImpact {
    /// Snapshot of the current book.
    pub before: ConcentrationSnapshot,
    /// Snapshot after the proposed trades.
    pub after: ConcentrationSnapshot,
    /// Validated wire delta.
    pub delta: PortfolioImpactDelta,
}

fn invalid(msg: impl Into<String>) -> AllocationError {
    AllocationError::InvalidArgument(msg.into())
}

/// Maps a `Decimal` checked-arithmetic `None` (overflow) to a typed error, so
/// caller-supplied magnitudes can never panic this crate.
fn checked(v: Option<Decimal>, what: &str) -> Result<Decimal, AllocationError> {
    v.ok_or_else(|| invalid(format!("{what} overflows decimal range")))
}

/// Overflow-checked sum.
fn checked_sum(
    values: impl IntoIterator<Item = Decimal>,
    what: &str,
) -> Result<Decimal, AllocationError> {
    values
        .into_iter()
        .try_fold(Decimal::ZERO, |acc, v| checked(acc.checked_add(v), what))
}

fn cov_entry(
    cov: &Covariance,
    a: &InstrumentId,
    b: &InstrumentId,
) -> Result<Decimal, AllocationError> {
    let row = cov
        .get(a)
        .ok_or_else(|| invalid(format!("missing covariance row for {a}")))?;
    row.get(b)
        .copied()
        .ok_or_else(|| invalid(format!("missing covariance entry for ({a}, {b})")))
}

/// `(Σw)_c = Σ_j cov[c][j]·w_j` over the instruments in `weights`.
fn sigma_w(
    cov: &Covariance,
    c: &InstrumentId,
    weights: &BTreeMap<InstrumentId, Decimal>,
) -> Result<Decimal, AllocationError> {
    let mut acc = Decimal::ZERO;
    for (j, wj) in weights {
        let term = checked(cov_entry(cov, c, j)?.checked_mul(*wj), "covariance product")?;
        acc = checked(acc.checked_add(term), "covariance product")?;
    }
    Ok(acc)
}

/// Euler risk shares `shareᵢ = wᵢ·(Σw)ᵢ / (wᵀΣw)`; they sum to 1.
///
/// A non-positive book variance `wᵀΣw ≤ 0` (a degenerate or non-PSD
/// covariance) has no risk decomposition and returns
/// [`AllocationError::SingularCovariance`].
pub fn euler_risk_shares(
    weights: &BTreeMap<InstrumentId, Decimal>,
    cov: &Covariance,
) -> Result<BTreeMap<InstrumentId, Decimal>, AllocationError> {
    let mut contributions = BTreeMap::new();
    let mut variance = Decimal::ZERO;
    for (id, w) in weights {
        let c = checked(
            w.checked_mul(sigma_w(cov, id, weights)?),
            "portfolio variance",
        )?;
        variance = checked(variance.checked_add(c), "portfolio variance")?;
        contributions.insert(id.clone(), c);
    }
    if variance <= Decimal::ZERO {
        return Err(AllocationError::SingularCovariance);
    }
    Ok(contributions
        .into_iter()
        .map(|(id, c)| (id, c / variance))
        .collect())
}

fn check_book(book: &BookValuation) -> Result<(), AllocationError> {
    let currency = book.cash.currency();
    for money in book.positions.values() {
        if money.currency() != currency {
            return Err(invalid("mixed currencies in book"));
        }
        if money.amount() < Decimal::ZERO {
            return Err(invalid("negative position value"));
        }
    }
    if book.cash.amount() < Decimal::ZERO {
        return Err(invalid("negative cash"));
    }
    Ok(())
}

/// Summarizes `book` (see [`ConcentrationSnapshot`]).
pub fn compute_concentration_snapshot(
    book: &BookValuation,
    classifications: &BTreeMap<InstrumentId, InstrumentClassification>,
    cov: Option<&Covariance>,
) -> Result<ConcentrationSnapshot, AllocationError> {
    check_book(book)?;
    let currency = book.cash.currency();
    let invested = checked_sum(
        book.positions.values().map(|m| m.amount()),
        "invested value",
    )?;
    let total_equity = checked(invested.checked_add(book.cash.amount()), "total equity")?;

    let mut weights = BTreeMap::new();
    if invested > Decimal::ZERO {
        for (id, money) in &book.positions {
            if money.amount() > Decimal::ZERO {
                weights.insert(id.clone(), money.amount() / invested);
            }
        }
    }
    snapshot_from_weights(
        currency,
        invested,
        total_equity,
        weights,
        classifications,
        cov,
    )
}

/// Validates a signed book (gap 0025): positions may be negative (shorts),
/// currencies must match, and cash may be negative only when
/// `allow_negative_cash` (margin financing).
fn check_signed_book(
    book: &BookValuation,
    allow_negative_cash: bool,
) -> Result<(), AllocationError> {
    let currency = book.cash.currency();
    if book.positions.values().any(|m| m.currency() != currency) {
        return Err(invalid("mixed currencies in book"));
    }
    if !allow_negative_cash && book.cash.amount() < Decimal::ZERO {
        return Err(invalid("negative cash"));
    }
    Ok(())
}

/// Signed-book counterpart of [`compute_concentration_snapshot`] (gap 0025).
///
/// Weights are over gross exposure `Σ|vᵢ|` (`|vᵢ| / gross`, zero omitted) so
/// they sum to 1, matching `tantra-risk`'s concentration gate; `invested` is
/// the gross exposure and `total_equity = Σvᵢ + cash` (signed). HHI,
/// effective N, sector / underlying weights and Euler risk shares are computed
/// over the gross weights. Negative cash is accepted (margin-financed books).
/// For long-only books the result equals [`compute_concentration_snapshot`].
pub fn compute_signed_concentration_snapshot(
    book: &BookValuation,
    classifications: &BTreeMap<InstrumentId, InstrumentClassification>,
    cov: Option<&Covariance>,
) -> Result<ConcentrationSnapshot, AllocationError> {
    check_signed_book(book, true)?;
    let currency = book.cash.currency();
    let gross = checked_sum(
        book.positions.values().map(|m| m.amount().abs()),
        "gross exposure",
    )?;
    let net = checked_sum(book.positions.values().map(|m| m.amount()), "net exposure")?;
    let total_equity = checked(net.checked_add(book.cash.amount()), "total equity")?;

    let mut weights = BTreeMap::new();
    if gross > Decimal::ZERO {
        for (id, money) in &book.positions {
            if !money.amount().is_zero() {
                weights.insert(id.clone(), money.amount().abs() / gross);
            }
        }
    }
    snapshot_from_weights(currency, gross, total_equity, weights, classifications, cov)
}

/// Builds a snapshot from already-computed gross `weights` (shared by the
/// long-only and signed entry points).
fn snapshot_from_weights(
    currency: Currency,
    invested: Decimal,
    total_equity: Decimal,
    weights: BTreeMap<InstrumentId, Decimal>,
    classifications: &BTreeMap<InstrumentId, InstrumentClassification>,
    cov: Option<&Covariance>,
) -> Result<ConcentrationSnapshot, AllocationError> {
    let hhi: Decimal = weights.values().map(|w| *w * *w).sum();
    let effective_n = if hhi.is_zero() {
        Decimal::ZERO
    } else {
        Decimal::ONE / hhi
    };
    let max_single_weight = weights.values().copied().max().unwrap_or(Decimal::ZERO);

    let mut sectors: BTreeMap<Sector, Decimal> = BTreeMap::new();
    let mut underlyings: BTreeMap<String, Decimal> = BTreeMap::new();
    for (id, w) in &weights {
        if let Some(class) = classifications.get(id) {
            if let Some(sector) = &class.sector {
                *sectors.entry(sector.clone()).or_default() += *w;
            }
            if let Some(u) = &class.underlying {
                *underlyings.entry(u.clone()).or_default() += *w;
            }
        }
    }
    let sector_weights = sectors
        .into_iter()
        .map(|(sector, weight)| SectorWeight { sector, weight })
        .collect();

    let risk_shares = match cov {
        Some(cov) if !weights.is_empty() => Some(euler_risk_shares(&weights, cov)?),
        Some(_) => Some(BTreeMap::new()),
        None => None,
    };

    Ok(ConcentrationSnapshot {
        total_equity: Money::new(total_equity, currency),
        invested: Money::new(invested, currency),
        weights,
        hhi,
        effective_n,
        max_single_weight,
        sector_weights,
        underlying_weights: underlyings,
        risk_shares,
    })
}

/// Applies `trades` in order at their prices. Buys spend cash, sells release
/// it; total equity is conserved (fees and slippage are excluded). Positions
/// that reach exactly zero are dropped.
pub fn apply_trades(
    book: &BookValuation,
    trades: &[ProposedTrade],
) -> Result<BookValuation, AllocationError> {
    check_book(book)?;
    let currency = book.cash.currency();
    let mut positions: BTreeMap<InstrumentId, Decimal> = book
        .positions
        .iter()
        .map(|(id, m)| (id.clone(), m.amount()))
        .collect();
    let mut cash = book.cash.amount();
    for trade in trades {
        let notional = checked(
            trade.price.value().checked_mul(trade.quantity.value()),
            "trade notional",
        )?;
        match trade.side {
            OrderSide::Buy => {
                if notional > cash {
                    return Err(invalid("insufficient cash for proposed trades"));
                }
                cash -= notional;
                if notional.is_zero() {
                    continue;
                }
                let held = positions.entry(trade.instrument.clone()).or_default();
                *held = checked(held.checked_add(notional), "position value")?;
            }
            OrderSide::Sell => {
                let held = positions
                    .get(&trade.instrument)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                if notional > held {
                    return Err(invalid(format!(
                        "sell exceeds held value for {}",
                        trade.instrument
                    )));
                }
                cash = checked(cash.checked_add(notional), "cash")?;
                let left = held - notional;
                if left.is_zero() {
                    positions.remove(&trade.instrument);
                } else {
                    positions.insert(trade.instrument.clone(), left);
                }
            }
        }
    }
    Ok(BookValuation {
        positions: positions
            .into_iter()
            .map(|(id, v)| (id, Money::new(v, currency)))
            .collect(),
        cash: Money::new(cash, currency),
    })
}

/// Signed-book counterpart of [`apply_trades`] (gap 0025). A buy raises a
/// position's signed value by the notional (a buy against a short reduces
/// `|v|` and may flip it long); a sell lowers it (opening or extending a
/// short). Cash moves by `-notional` on a buy and `+notional` on a sell, and
/// may go negative only when `allow_margin`. Total equity is conserved and
/// positions reaching exactly zero are dropped.
pub fn apply_trades_signed(
    book: &BookValuation,
    trades: &[ProposedTrade],
    allow_margin: bool,
) -> Result<BookValuation, AllocationError> {
    check_signed_book(book, allow_margin)?;
    let currency = book.cash.currency();
    let mut positions: BTreeMap<InstrumentId, Decimal> = book
        .positions
        .iter()
        .map(|(id, m)| (id.clone(), m.amount()))
        .collect();
    let mut cash = book.cash.amount();
    for trade in trades {
        let notional = checked(
            trade.price.value().checked_mul(trade.quantity.value()),
            "trade notional",
        )?;
        let (cash_delta, value_delta) = match trade.side {
            OrderSide::Buy => (-notional, notional),
            OrderSide::Sell => (notional, -notional),
        };
        cash = checked(cash.checked_add(cash_delta), "cash")?;
        if cash < Decimal::ZERO && !allow_margin {
            return Err(invalid("insufficient cash for proposed trades"));
        }
        if notional.is_zero() {
            continue;
        }
        let held = positions
            .get(&trade.instrument)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let updated = checked(held.checked_add(value_delta), "position value")?;
        if updated.is_zero() {
            positions.remove(&trade.instrument);
        } else {
            positions.insert(trade.instrument.clone(), updated);
        }
    }
    Ok(BookValuation {
        positions: positions
            .into_iter()
            .map(|(id, v)| (id, Money::new(v, currency)))
            .collect(),
        cash: Money::new(cash, currency),
    })
}

fn check_limit(name: &str, v: Decimal) -> Result<(), AllocationError> {
    if v < Decimal::ZERO || v > Decimal::ONE {
        return Err(invalid(format!("{name} limit must be within [0, 1]")));
    }
    Ok(())
}

fn marginal_correlations(
    before: &ConcentrationSnapshot,
    trades: &[ProposedTrade],
    cov: &Covariance,
) -> Result<Vec<MarginalCorrelation>, AllocationError> {
    if before.invested.amount() <= Decimal::ZERO || before.weights.is_empty() {
        return Ok(Vec::new());
    }
    let mut book_variance = Decimal::ZERO;
    for (id, w) in &before.weights {
        let c = checked(
            w.checked_mul(sigma_w(cov, id, &before.weights)?),
            "book variance",
        )?;
        book_variance = checked(book_variance.checked_add(c), "book variance")?;
    }
    let traded: BTreeSet<&InstrumentId> = trades.iter().map(|t| &t.instrument).collect();
    let mut out = Vec::new();
    for c in traded {
        let sigma_cc = cov_entry(cov, c, c)?;
        let numerator = sigma_w(cov, c, &before.weights)?;
        let product = checked(
            sigma_cc.checked_mul(book_variance),
            "correlation denominator",
        )?;
        if product <= Decimal::ZERO {
            continue;
        }
        let Some(denominator) = product.sqrt() else {
            continue;
        };
        if denominator.is_zero() {
            continue;
        }
        let rho = (numerator / denominator)
            .max(-Decimal::ONE)
            .min(Decimal::ONE);
        out.push(MarginalCorrelation {
            instrument: c.clone(),
            correlation: rho,
        });
    }
    Ok(out)
}

fn flags(
    before: &ConcentrationSnapshot,
    after: &ConcentrationSnapshot,
    limits: &ConcentrationLimits,
) -> Vec<AccumulationFlag> {
    let mut out = Vec::new();
    let mut singles: Vec<(String, Decimal, Decimal)> = after
        .weights
        .iter()
        .map(|(id, w)| {
            (
                id.to_string(),
                *w,
                before.weights.get(id).copied().unwrap_or(Decimal::ZERO),
            )
        })
        .collect();
    singles.sort();
    for (subject, w_after, w_before) in singles {
        if w_after > limits.max_single_name && w_after > w_before {
            out.push(AccumulationFlag {
                kind: AccumulationKind::SingleName,
                subject,
                weight_after: w_after,
                limit: limits.max_single_name,
            });
        }
    }
    for sw in &after.sector_weights {
        let w_before = before
            .sector_weights
            .iter()
            .find(|b| b.sector == sw.sector)
            .map_or(Decimal::ZERO, |b| b.weight);
        if sw.weight > limits.max_sector && sw.weight > w_before {
            out.push(AccumulationFlag {
                kind: AccumulationKind::Sector,
                subject: sw.sector.as_str().to_owned(),
                weight_after: sw.weight,
                limit: limits.max_sector,
            });
        }
    }
    if let Some(limit) = limits.max_underlying {
        for (u, w_after) in &after.underlying_weights {
            let w_before = before
                .underlying_weights
                .get(u)
                .copied()
                .unwrap_or(Decimal::ZERO);
            if *w_after > limit && *w_after > w_before {
                out.push(AccumulationFlag {
                    kind: AccumulationKind::Underlying,
                    subject: u.clone(),
                    weight_after: *w_after,
                    limit,
                });
            }
        }
    }
    out
}

fn instrument_weights(snapshot: &ConcentrationSnapshot) -> Vec<InstrumentWeight> {
    snapshot
        .weights
        .iter()
        .map(|(instrument, weight)| InstrumentWeight {
            instrument: instrument.clone(),
            weight: *weight,
        })
        .collect()
}

/// Computes the before / after concentration of `current` under
/// `proposed_trades`, with marginal correlations (when `cov` is given) and
/// accumulation flags (a limit is flagged when breached *and* the trade
/// increased that weight).
pub fn compute_impact_delta(
    current: &BookValuation,
    proposed_trades: &[ProposedTrade],
    classifications: &BTreeMap<InstrumentId, InstrumentClassification>,
    limits: &ConcentrationLimits,
    cov: Option<&Covariance>,
) -> Result<ConcentrationImpact, AllocationError> {
    impact_delta_with(
        current,
        proposed_trades,
        classifications,
        limits,
        cov,
        apply_trades,
        compute_concentration_snapshot,
    )
}

/// Signed-book counterpart of [`compute_impact_delta`] (gap 0025): shorts are
/// allowed, weights are gross, and cash may go negative only when
/// `allow_margin`. Marginal correlations use the gross weights.
pub fn compute_signed_impact_delta(
    current: &BookValuation,
    proposed_trades: &[ProposedTrade],
    classifications: &BTreeMap<InstrumentId, InstrumentClassification>,
    limits: &ConcentrationLimits,
    cov: Option<&Covariance>,
    allow_margin: bool,
) -> Result<ConcentrationImpact, AllocationError> {
    impact_delta_with(
        current,
        proposed_trades,
        classifications,
        limits,
        cov,
        |book, trades| apply_trades_signed(book, trades, allow_margin),
        compute_signed_concentration_snapshot,
    )
}

type SnapshotFn = fn(
    &BookValuation,
    &BTreeMap<InstrumentId, InstrumentClassification>,
    Option<&Covariance>,
) -> Result<ConcentrationSnapshot, AllocationError>;

fn impact_delta_with(
    current: &BookValuation,
    proposed_trades: &[ProposedTrade],
    classifications: &BTreeMap<InstrumentId, InstrumentClassification>,
    limits: &ConcentrationLimits,
    cov: Option<&Covariance>,
    apply: impl FnOnce(&BookValuation, &[ProposedTrade]) -> Result<BookValuation, AllocationError>,
    snapshot: SnapshotFn,
) -> Result<ConcentrationImpact, AllocationError> {
    check_limit("single-name", limits.max_single_name)?;
    check_limit("sector", limits.max_sector)?;
    if let Some(u) = limits.max_underlying {
        check_limit("underlying", u)?;
    }
    let after_book = apply(current, proposed_trades)?;
    let before = snapshot(current, classifications, cov)?;
    let after = snapshot(&after_book, classifications, cov)?;
    let correlations = match cov {
        Some(cov) => marginal_correlations(&before, proposed_trades, cov)?,
        None => Vec::new(),
    };
    let delta = PortfolioImpactDelta::try_new(PortfolioImpactDeltaParts {
        total_equity_before: before.total_equity,
        total_equity_after: after.total_equity,
        hhi_before: before.hhi,
        hhi_after: after.hhi,
        effective_n_before: before.effective_n,
        effective_n_after: after.effective_n,
        max_single_weight_before: before.max_single_weight,
        max_single_weight_after: after.max_single_weight,
        sector_weights_before: before.sector_weights.clone(),
        sector_weights_after: after.sector_weights.clone(),
        instrument_weights_before: instrument_weights(&before),
        instrument_weights_after: instrument_weights(&after),
        marginal_correlations: correlations,
        single_point_accumulation_flags: flags(&before, &after, limits),
    })
    .map_err(|e| invalid(e.to_string()))?;
    Ok(ConcentrationImpact {
        before,
        after,
        delta,
    })
}
