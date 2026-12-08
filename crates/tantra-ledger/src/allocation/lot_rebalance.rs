//! Full-pool equal-weight lot rebalancer (tantra-ledger gap 0027).
//!
//! Exact-`Decimal` port of the Python `rebalance_equal_weight_lot_pool`:
//! each tranche ("lot") adds `lots * sum(prices)` of fresh budget to the pool,
//! the whole pool (cash + holdings) is re-targeted to equal weights in whole
//! shares, overweight names are trimmed first, then underweight names are
//! bought largest-gap-first while affordable, and leftover cash optionally
//! sweeps into the most underweight names one share at a time.
//!
//! Pure domain code: no I/O, no clock, no floats.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use tantra_core::{
    Currency, FeeEstimateRequest, FeeProduct, FeeSchedulePort, InstrumentKind, OrderSide,
};

use super::{AllocationError, InstrumentId, Money, Price, Quantity};

/// Tunables for [`rebalance_equal_weight_lot_pool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebalanceConfig {
    /// Spend residual cash on one-share buys of the most underweight names.
    pub sweep_residual: bool,
    /// Denominator `N` for the per-stock target; defaults to `prices.len()`.
    pub basket_size: Option<usize>,
}

impl Default for RebalanceConfig {
    fn default() -> Self {
        Self {
            sweep_residual: true,
            basket_size: None,
        }
    }
}

/// Result of an equal-weight pool rebalance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EqualWeightRebalancePlan {
    /// Fresh budget injected this tranche: `lots * sum(prices)`.
    pub sip_budget: Money,
    /// Pool cash + budget + market value of holdings, before any trade.
    pub total_equity_before_trades: Money,
    /// Equal-weight target value per stock.
    pub per_stock_target: Money,
    /// Whole-share target quantity per instrument.
    pub target_quantities: BTreeMap<InstrumentId, Quantity>,
    /// Shares sold per instrument.
    pub sells: BTreeMap<InstrumentId, Quantity>,
    /// Shares bought per instrument (including residual sweep).
    pub buys: BTreeMap<InstrumentId, Quantity>,
    /// Total estimated fees across all trades.
    pub fees: Money,
    /// Cash left after all trades.
    pub cash_after: Money,
    /// Instruments with zero final quantity, sorted.
    pub unaffordable: Vec<InstrumentId>,
}

fn invalid(msg: impl Into<String>) -> AllocationError {
    AllocationError::InvalidArgument(msg.into())
}

fn overflow() -> AllocationError {
    invalid("lot rebalance overflows decimal range")
}

fn add(a: Decimal, b: Decimal) -> Result<Decimal, AllocationError> {
    a.checked_add(b).ok_or_else(overflow)
}

fn sub(a: Decimal, b: Decimal) -> Result<Decimal, AllocationError> {
    a.checked_sub(b).ok_or_else(overflow)
}

fn mul(a: Decimal, b: Decimal) -> Result<Decimal, AllocationError> {
    a.checked_mul(b).ok_or_else(overflow)
}

fn qty_of(v: Decimal) -> Result<Quantity, AllocationError> {
    Quantity::try_new(v).map_err(|e| invalid(format!("invalid quantity {v}: {e}")))
}

fn sum_prices(prices: &BTreeMap<InstrumentId, Price>) -> Result<Decimal, AllocationError> {
    prices
        .values()
        .try_fold(Decimal::ZERO, |acc, p| add(acc, p.value()))
}

fn validate_prices(prices: &BTreeMap<InstrumentId, Price>) -> Result<(), AllocationError> {
    if prices.is_empty() {
        return Err(invalid("prices must be non-empty"));
    }
    if let Some((id, _)) = prices.iter().find(|(_, p)| p.value() <= Decimal::ZERO) {
        return Err(invalid(format!("price for {id} must be positive")));
    }
    Ok(())
}

fn basket_denominator(len: usize, basket: Option<usize>) -> Result<Decimal, AllocationError> {
    let n = basket.unwrap_or(len);
    if n < len || n == 0 {
        return Err(invalid(format!(
            "basket_size {n} must be >= number of priced instruments {len}"
        )));
    }
    Ok(Decimal::from(n as u64))
}

struct Fees<'a> {
    port: &'a dyn FeeSchedulePort,
    ccy: Currency,
}

impl Fees<'_> {
    fn estimate(
        &self,
        id: &InstrumentId,
        side: OrderSide,
        price: Price,
        qty: Decimal,
    ) -> Result<Decimal, AllocationError> {
        if qty <= Decimal::ZERO {
            return Ok(Decimal::ZERO);
        }
        let total = self
            .port
            .estimate_order_fees(&FeeEstimateRequest {
                instrument: id.clone(),
                instrument_kind: InstrumentKind::Equity,
                side,
                price,
                quantity: qty_of(qty)?,
                product: FeeProduct::Delivery,
            })
            .map_err(|e| invalid(format!("fee estimation failed: {e}")))?
            .total()
            .map_err(|e| invalid(format!("fee estimation failed: {e}")))?;
        if total.currency() != self.ccy {
            return Err(invalid(format!(
                "fee estimation failed: fees in {} for a {} book",
                total.currency(),
                self.ccy
            )));
        }
        Ok(total.amount())
    }
}

/// Rebalances the whole pool (cash plus holdings plus `lots` fresh tranches)
/// to equal whole-share weights. See the module docs and tantra-ledger gap 0027.
///
/// `lots == 0` is a cashless rebalance. Errors (all `InvalidArgument`): empty
/// or non-positive prices, negative `lots`, held instruments missing from
/// `prices`, `basket_size` smaller than the universe, fee-port failures, or a
/// fee currency differing from `pool_cash`.
pub fn rebalance_equal_weight_lot_pool(
    prices: &BTreeMap<InstrumentId, Price>,
    held: &BTreeMap<InstrumentId, Quantity>,
    pool_cash: Money,
    lots: Decimal,
    fee_port: &dyn FeeSchedulePort,
    config: &RebalanceConfig,
) -> Result<EqualWeightRebalancePlan, AllocationError> {
    validate_prices(prices)?;
    if lots < Decimal::ZERO {
        return Err(invalid("lots must be non-negative"));
    }
    if let Some(id) = held.keys().find(|id| !prices.contains_key(*id)) {
        return Err(invalid(format!("held instrument {id} has no price")));
    }
    let ccy = pool_cash.currency();
    let n = basket_denominator(prices.len(), config.basket_size)?;
    let fees = Fees {
        port: fee_port,
        ccy,
    };

    let sip_budget = mul(lots, sum_prices(prices)?)?;
    let mut cash = add(pool_cash.amount(), sip_budget)?;
    let mut held_value = Decimal::ZERO;
    let mut qty: BTreeMap<InstrumentId, Decimal> = BTreeMap::new();
    for (id, p) in prices {
        let q = held.get(id).map_or(Decimal::ZERO, |q| q.value());
        held_value = add(held_value, mul(q, p.value())?)?;
        qty.insert(id.clone(), q);
    }
    let total_equity = add(cash, held_value)?;
    let per_stock_target = if total_equity <= Decimal::ZERO {
        Decimal::ZERO
    } else {
        total_equity.checked_div(n).ok_or_else(overflow)?
    };

    let mut desired: BTreeMap<InstrumentId, Decimal> = BTreeMap::new();
    for (id, p) in prices {
        let d = per_stock_target
            .checked_div(p.value())
            .ok_or_else(overflow)?
            .floor();
        desired.insert(id.clone(), d);
    }

    let mut total_fees = Decimal::ZERO;
    let mut sells: BTreeMap<InstrumentId, Decimal> = BTreeMap::new();
    let mut buys: BTreeMap<InstrumentId, Decimal> = BTreeMap::new();

    // Sells first, sorted by id (BTreeMap order).
    for (id, p) in prices {
        let have = qty[id];
        let want = desired[id];
        if have > want {
            let excess = sub(have, want)?;
            let fee = fees.estimate(id, OrderSide::Sell, *p, excess)?;
            let notional = mul(excess, p.value())?;
            cash = sub(add(cash, notional)?, fee)?;
            total_fees = add(total_fees, fee)?;
            qty.insert(id.clone(), want);
            sells.insert(id.clone(), excess);
        }
    }

    // Buys: largest value gap first.
    let mut candidates: Vec<(Decimal, InstrumentId)> = Vec::new();
    for (id, p) in prices {
        let gap = sub(desired[id], qty[id])?;
        if gap > Decimal::ZERO {
            candidates.push((-mul(gap, p.value())?, id.clone()));
        }
    }
    candidates.sort();
    for (_, id) in candidates {
        let p = prices[&id];
        let gap = sub(desired[&id], qty[&id])?;
        let affordable = cash
            .checked_div(p.value())
            .ok_or_else(overflow)?
            .floor()
            .max(Decimal::ZERO);
        let mut add_qty = gap.min(affordable);
        while add_qty > Decimal::ZERO {
            let notional = mul(add_qty, p.value())?;
            let fee = fees.estimate(&id, OrderSide::Buy, p, add_qty)?;
            if add(notional, fee)? <= cash {
                cash = sub(cash, add(notional, fee)?)?;
                total_fees = add(total_fees, fee)?;
                qty.insert(id.clone(), add(qty[&id], add_qty)?);
                buys.insert(id.clone(), add_qty);
                break;
            }
            add_qty = sub(add_qty, Decimal::ONE)?;
        }
    }

    // Residual sweep: one share at a time into the most underweight name.
    if config.sweep_residual && cash > Decimal::ZERO && per_stock_target > Decimal::ZERO {
        loop {
            let mut best: Option<((Decimal, Decimal, InstrumentId), Decimal)> = None;
            for (id, p) in prices {
                let value = mul(qty[id], p.value())?;
                if value >= per_stock_target {
                    continue;
                }
                let fee = fees.estimate(id, OrderSide::Buy, *p, Decimal::ONE)?;
                if add(p.value(), fee)? > cash {
                    continue;
                }
                let key = (sub(value, per_stock_target)?, p.value(), id.clone());
                if best.as_ref().is_none_or(|(k, _)| key < *k) {
                    best = Some((key, fee));
                }
            }
            let Some(((_, _, id), fee)) = best else { break };
            let price = prices[&id].value();
            cash = sub(cash, add(price, fee)?)?;
            total_fees = add(total_fees, fee)?;
            qty.insert(id.clone(), add(qty[&id], Decimal::ONE)?);
            let bought = buys.get(&id).copied().unwrap_or(Decimal::ZERO);
            buys.insert(id, add(bought, Decimal::ONE)?);
        }
    }

    let unaffordable: Vec<InstrumentId> = qty
        .iter()
        .filter(|(_, q)| **q == Decimal::ZERO)
        .map(|(id, _)| id.clone())
        .collect();
    let to_map = |m: &BTreeMap<InstrumentId, Decimal>| {
        m.iter()
            .map(|(k, v)| Ok((k.clone(), qty_of(*v)?)))
            .collect::<Result<BTreeMap<_, _>, AllocationError>>()
    };

    Ok(EqualWeightRebalancePlan {
        sip_budget: Money::new(sip_budget, ccy),
        total_equity_before_trades: Money::new(total_equity, ccy),
        per_stock_target: Money::new(per_stock_target, ccy),
        target_quantities: to_map(&desired)?,
        sells: to_map(&sells)?,
        buys: to_map(&buys)?,
        fees: Money::new(total_fees, ccy),
        cash_after: Money::new(cash, ccy),
        unaffordable,
    })
}

/// Drops instruments whose price exceeds the first-tranche per-stock target
/// `(pool_cash + lots * sum(prices)) / N`. Returns `(active_prices, ignored)`
/// with `ignored` sorted. Never drops everything: unless some but not all
/// instruments exceed the target, all prices are returned with an empty
/// ignored vector. Mirrors Python `prune_unaffordable_first_sip`.
pub fn prune_unaffordable_first_tranche(
    prices: &BTreeMap<InstrumentId, Price>,
    pool_cash: Money,
    lots: Decimal,
) -> Result<(BTreeMap<InstrumentId, Price>, Vec<InstrumentId>), AllocationError> {
    validate_prices(prices)?;
    if lots < Decimal::ZERO {
        return Err(invalid("lots must be non-negative"));
    }
    let n = Decimal::from(prices.len() as u64);
    let budget = add(pool_cash.amount(), mul(lots, sum_prices(prices)?)?)?;
    let target = budget.checked_div(n).ok_or_else(overflow)?;
    let dropped: Vec<InstrumentId> = prices
        .iter()
        .filter(|(_, p)| p.value() > target)
        .map(|(id, _)| id.clone())
        .collect();
    if dropped.is_empty() || dropped.len() == prices.len() {
        return Ok((prices.clone(), Vec::new()));
    }
    let active = prices
        .iter()
        .filter(|(id, _)| !dropped.contains(id))
        .map(|(id, p)| (id.clone(), *p))
        .collect();
    Ok((active, dropped))
}
