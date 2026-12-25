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

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tantra_core::{
    Currency, FeeEstimateRequest, FeeProduct, FeeSchedulePort, InstrumentKind, OrderSide,
};

use crate::performance::{ValuationPoint, twrr_series, xirr};

use super::{AllocationError, InstrumentId, Money, Price, Quantity};

/// Tunables for [`rebalance_equal_weight_lot_pool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EqualWeightRebalancePlan {
    /// Fresh budget injected this tranche: `lots * sum(prices)`.
    pub sip_budget: Money,
    /// Pool cash + budget + market value of holdings, before any trade.
    pub total_equity_before_trades: Money,
    /// Equal-weight target value per stock.
    pub per_stock_target: Money,
    /// Post-trade whole-share quantity per instrument (may be below the ideal target when cash-limited).
    #[serde(with = "super::cashflow_mpo::instrument_map")]
    pub target_quantities: BTreeMap<InstrumentId, Quantity>,
    /// Shares sold per instrument.
    #[serde(with = "super::cashflow_mpo::instrument_map")]
    pub sells: BTreeMap<InstrumentId, Quantity>,
    /// Shares bought per instrument (including residual sweep).
    #[serde(with = "super::cashflow_mpo::instrument_map")]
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
                commodity_class: None,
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
        target_quantities: to_map(&qty)?,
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

/// One dated session of a lot-SIP simulation (tantra-ledger gap 0027).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LotSipSession {
    /// Session date; strictly ascending across a simulation.
    pub date: NaiveDate,
    /// Prices of ONLY the instruments listed/priced this session.
    #[serde(with = "super::cashflow_mpo::instrument_map")]
    pub prices: BTreeMap<InstrumentId, Price>,
    /// Fresh lots to invest this session (`>= 0`; `0` = cashless rebalance).
    #[serde(with = "tantra_core::decimal_wire")]
    pub lots: Decimal,
}

/// Configuration for [`simulate_equal_weight_lot_sip`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LotSipConfig {
    /// Per-session rebalance tunables.
    pub rebalance: RebalanceConfig,
    /// Prune names unaffordable in the first tranche, permanently.
    pub ignore_unaffordable: bool,
}

/// One executed rebalance within a simulation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LotSipRebalanceRecord {
    /// Session date.
    pub date: NaiveDate,
    /// The plan executed on that date.
    pub plan: EqualWeightRebalancePlan,
}

/// A held instrument valued at an earlier session's price because the current
/// session carried no price for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleValuation {
    /// Session whose equity point used the stale price.
    pub date: NaiveDate,
    /// The held instrument.
    pub instrument: InstrumentId,
    /// Session date the price was observed on.
    pub priced_on: NaiveDate,
    /// The last known price used for the valuation.
    pub price: Price,
}

/// Outcome of [`simulate_equal_weight_lot_sip`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LotSipSimulation {
    /// Cash plus holdings at each session's prices, after that session's trades.
    pub equity_curve: Vec<(NaiveDate, Money)>,
    /// Executed plans, one per session.
    pub rebalances: Vec<LotSipRebalanceRecord>,
    /// Whole-share holdings at the end (zero-quantity names included once priced).
    #[serde(with = "super::cashflow_mpo::instrument_map")]
    pub final_holdings: BTreeMap<InstrumentId, Quantity>,
    /// Cash at the end.
    pub final_cash: Money,
    /// Instruments pruned on the first session, excluded for the whole run.
    pub ignored_unaffordable: Vec<InstrumentId>,
    /// Universe instruments (incl. ignored) with zero quantity at the END of the run (not "ever held"), sorted.
    pub never_held: Vec<InstrumentId>,
    /// Held instruments valued at a last known price, in session then instrument order.
    #[serde(default)]
    pub stale_valuations: Vec<StaleValuation>,
    /// Instruments with a positive held quantity after any session, sorted.
    #[serde(default)]
    pub ever_held: Vec<InstrumentId>,
    /// Initial cash plus every session's SIP budget.
    pub total_contributed: Money,
    /// Money-weighted annualised return; `None` if undefined.
    #[serde(default, with = "tantra_core::decimal_wire::option")]
    pub xirr: Option<Decimal>,
    /// Cumulative time-weighted return; `None` if undefined.
    #[serde(default, with = "tantra_core::decimal_wire::option")]
    pub twrr: Option<Decimal>,
}

/// Simulates an equal-weight lot SIP over caller-supplied dated sessions.
///
/// `initial_cash` is an external deposit on `sessions[0].date` and the starting
/// pool cash. Instruments absent from a session's prices are excluded from that
/// session's denominator; held instruments absent from a session are carried
/// untouched and marked to their last known price in that session's equity
/// point, each such valuation being recorded in `stale_valuations` (gap 0027).
/// Errors (`InvalidArgument`): empty sessions, non-ascending
/// dates, empty session prices, plus any rebalance error. See tantra-ledger
/// gap 0027.
pub fn simulate_equal_weight_lot_sip(
    initial_cash: Money,
    sessions: &[LotSipSession],
    fee_port: &dyn FeeSchedulePort,
    config: &LotSipConfig,
) -> Result<LotSipSimulation, AllocationError> {
    if sessions.is_empty() {
        return Err(invalid("sessions must be non-empty"));
    }
    for (i, s) in sessions.iter().enumerate() {
        if s.prices.is_empty() {
            return Err(invalid(format!("session {} has empty prices", s.date)));
        }
        if i > 0 && s.date <= sessions[i - 1].date {
            return Err(invalid("session dates must be strictly ascending"));
        }
    }
    let ccy = initial_cash.currency();
    let mut universe: std::collections::BTreeSet<InstrumentId> = std::collections::BTreeSet::new();
    for s in sessions {
        universe.extend(s.prices.keys().cloned());
    }

    let mut held: BTreeMap<InstrumentId, Quantity> = BTreeMap::new();
    let mut cash = initial_cash;
    let mut ignored: Vec<InstrumentId> = Vec::new();
    let mut equity_curve = Vec::with_capacity(sessions.len());
    let mut rebalances = Vec::with_capacity(sessions.len());
    let mut flows: Vec<(NaiveDate, Money)> = Vec::new();
    let mut points: Vec<ValuationPoint> = Vec::with_capacity(sessions.len());
    let mut total = Decimal::ZERO;
    let mut last_price: BTreeMap<InstrumentId, (NaiveDate, Price)> = BTreeMap::new();
    let mut stale_valuations: Vec<StaleValuation> = Vec::new();
    let mut ever_held: std::collections::BTreeSet<InstrumentId> = std::collections::BTreeSet::new();

    for (i, s) in sessions.iter().enumerate() {
        let mut active: BTreeMap<InstrumentId, Price> = s
            .prices
            .iter()
            .filter(|(id, _)| !ignored.contains(id))
            .map(|(id, p)| (id.clone(), *p))
            .collect();
        if i == 0 && config.ignore_unaffordable {
            let (kept, dropped) = prune_unaffordable_first_tranche(&active, cash, s.lots)?;
            active = kept;
            ignored = dropped;
        }
        let held_subset: BTreeMap<InstrumentId, Quantity> = held
            .iter()
            .filter(|(id, _)| active.contains_key(*id))
            .map(|(id, q)| (id.clone(), *q))
            .collect();
        let plan = rebalance_equal_weight_lot_pool(
            &active,
            &held_subset,
            cash,
            s.lots,
            fee_port,
            &config.rebalance,
        )?;
        for (id, q) in &plan.target_quantities {
            held.insert(id.clone(), *q);
        }
        cash = plan.cash_after;
        let mut equity = cash.amount();
        for (id, p) in &s.prices {
            last_price.insert(id.clone(), (s.date, *p));
        }
        for (id, q) in &held {
            if q.value() <= Decimal::ZERO {
                continue;
            }
            ever_held.insert(id.clone());
            let price = match s.prices.get(id) {
                Some(p) => *p,
                None => {
                    let (priced_on, p) = last_price
                        .get(id)
                        .copied()
                        .ok_or_else(|| invalid(format!("no price known for held {id}")))?;
                    stale_valuations.push(StaleValuation {
                        date: s.date,
                        instrument: id.clone(),
                        priced_on,
                        price: p,
                    });
                    p
                }
            };
            equity = add(equity, mul(q.value(), price.value())?)?;
        }
        let mut flow = plan.sip_budget.amount();
        if i == 0 {
            flow = add(flow, initial_cash.amount())?;
        }
        if flow > Decimal::ZERO {
            flows.push((s.date, Money::new(flow, ccy)));
            total = add(total, flow)?;
        }
        let equity_m = Money::new(equity, ccy);
        points.push(ValuationPoint {
            date: s.date,
            market_value: equity_m,
            external_flow: Money::new(flow, ccy),
        });
        equity_curve.push((s.date, equity_m));
        rebalances.push(LotSipRebalanceRecord { date: s.date, plan });
    }

    let last = equity_curve
        .last()
        .copied()
        .ok_or_else(|| invalid("sessions must be non-empty"))?;
    let xirr_v = xirr(&flows, last).ok();
    let twrr_v = twrr_series(&points)
        .ok()
        .and_then(|v| v.last().map(|(_, r)| *r));
    let never_held: Vec<InstrumentId> = universe
        .iter()
        .filter(|id| held.get(*id).is_none_or(|q| q.value() == Decimal::ZERO))
        .cloned()
        .collect();

    Ok(LotSipSimulation {
        equity_curve,
        rebalances,
        final_holdings: held,
        final_cash: cash,
        ignored_unaffordable: ignored,
        never_held,
        stale_valuations,
        ever_held: ever_held.into_iter().collect(),
        total_contributed: Money::new(total, ccy),
        xirr: xirr_v,
        twrr: twrr_v,
    })
}
