//! Periodic cash-flow (SIP) discrete multi-period allocator
//! (plan 0007 / gap 0024).
//!
//! Given a [`CashFlowSchedule`] (initial capital plus periodic contributions),
//! a trading calendar, a held book and one forecast per scheduled
//! contribution, [`multi_period_cashflow_optimize`] walks the expanded
//! schedule in order. At every contribution it:
//!
//! 1. adds the contribution to carried cash,
//! 2. solves the configured objective over the universe on the *whole* book
//!    (existing holdings plus new money),
//! 3. splits the new money **buy-only** (a SIP never sells) by target
//!    deficit: names already at or above target receive nothing until the
//!    others catch up (the anti-accumulation rule over existing + new
//!    holdings, so new money never tops up a name or group above its target),
//! 4. rounds to whole lots with [`allocate_discrete`] and shrinks the budget
//!    until purchases plus fees fit in the available cash, and
//! 5. carries the unspent remainder forward.
//!
//! Fees come from a [`FeeSchedulePort`] (implemented in L2
//! `tantra-market-finance`; this L1 crate depends only on the port). The
//! dated [`CashFlowMpoPlan::contributions`] feed
//! `tantra-ledger-performance::xirr`.
//!
//! Pure, deterministic, zero-I/O, zero-clock and zero-float.

use std::collections::BTreeMap;
use std::fmt::Display;

use chrono::{NaiveDate, NaiveTime};
use rust_decimal::Decimal;
use tantra_core::{
    CashFlowKind, CashFlowSchedule, FeeEstimateRequest, FeeProduct, FeeSchedulePort,
    InstrumentKind, OrderSide, TradingCalendar,
};

use super::{
    AllocationError, AllocationObjective, Constraint, Covariance, InstrumentId, Money,
    PortfolioState, Price, Quantity, TargetWeights, allocate_discrete, optimize,
};

/// Maximum budget-shrinking iterations before greedy lot removal.
const MAX_FIT_ITERATIONS: usize = 16;

/// Held book in whole units plus free cash (single currency).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBook {
    /// Held quantities per instrument.
    pub holdings: BTreeMap<InstrumentId, Quantity>,
    /// Free cash.
    pub cash: Money,
}

/// Forecast inputs for one scheduled contribution (index-aligned with the
/// expanded schedule events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashFlowMpoStep {
    /// Prices at this contribution date.
    pub prices: BTreeMap<InstrumentId, Price>,
    /// Expected returns for the solve.
    pub expected_returns: BTreeMap<InstrumentId, Decimal>,
    /// Covariance for the solve.
    pub covariance: Covariance,
}

/// Configuration of the cash-flow allocator.
#[derive(Debug, Clone, PartialEq)]
pub struct CashFlowMpoConfig {
    /// Objective solved at every contribution.
    pub objective: AllocationObjective,
    /// Weight / group constraints.
    pub constraints: Vec<Constraint>,
    /// Ordered solve universe; must contain every held instrument.
    pub universe: Vec<InstrumentId>,
    /// Lot sizes (default 1).
    pub lot_sizes: BTreeMap<InstrumentId, Quantity>,
    /// Instrument kinds for fee estimation (default `Equity`).
    pub instrument_kinds: BTreeMap<InstrumentId, InstrumentKind>,
    /// Fee product (e.g. `Delivery` for a SIP).
    pub product: FeeProduct,
}

/// One planned purchase line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedBuy {
    /// Instrument bought.
    pub instrument: InstrumentId,
    /// Whole-lot quantity.
    pub quantity: Quantity,
    /// Price used.
    pub price: Price,
    /// `quantity * price`.
    pub notional: Money,
    /// Estimated fees for the leg.
    pub fees: Money,
}

/// One processed contribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashFlowMpoPeriod {
    /// Installment index (0 = initial capital).
    pub installment: u16,
    /// Initial or periodic.
    pub kind: CashFlowKind,
    /// Contribution date (IST, trading-day rolled).
    pub date_ist: NaiveDate,
    /// The contribution amount.
    pub contribution: Money,
    /// Carried cash plus contribution.
    pub cash_available: Money,
    /// Optimizer target over the universe.
    pub target_weights: BTreeMap<InstrumentId, Decimal>,
    /// Non-zero buy lines sorted by instrument.
    pub buys: Vec<PlannedBuy>,
    /// Total fees this period.
    pub fees: Money,
    /// `cash_available - sum(notional) - fees` (>= 0).
    pub cash_carried_forward: Money,
    /// Holdings after this period's buys.
    pub holdings_after: BTreeMap<InstrumentId, Quantity>,
    /// Holdings at this step's prices plus carried cash.
    pub book_value_after: Money,
}

/// Full plan across the schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashFlowMpoPlan {
    /// Id of the fee schedule used.
    pub fee_schedule_id: String,
    /// Per-contribution results.
    pub periods: Vec<CashFlowMpoPeriod>,
    /// Sum of all contributions.
    pub total_contributed: Money,
    /// Sum of all buy notionals.
    pub total_invested: Money,
    /// Sum of all fees.
    pub total_fees: Money,
    /// Cash left at the end.
    pub final_cash: Money,
    /// Holdings at the end.
    pub final_holdings: BTreeMap<InstrumentId, Quantity>,
    /// Dated contributions, ready for `tantra-ledger-performance::xirr`.
    pub contributions: Vec<(NaiveDate, Money)>,
}

fn invalid(msg: impl Into<String>) -> AllocationError {
    AllocationError::InvalidArgument(msg.into())
}

fn overflow() -> AllocationError {
    invalid("cash-flow allocation overflows decimal range")
}

fn core_err(e: impl Display) -> AllocationError {
    AllocationError::InvalidArgument(e.to_string())
}

fn mul(a: Decimal, b: Decimal) -> Result<Decimal, AllocationError> {
    a.checked_mul(b).ok_or_else(overflow)
}

fn add(a: Decimal, b: Decimal) -> Result<Decimal, AllocationError> {
    a.checked_add(b).ok_or_else(overflow)
}

fn sub(a: Decimal, b: Decimal) -> Result<Decimal, AllocationError> {
    a.checked_sub(b).ok_or_else(overflow)
}

fn div(a: Decimal, b: Decimal) -> Result<Decimal, AllocationError> {
    a.checked_div(b).ok_or_else(overflow)
}

struct Pricer<'a> {
    fee_port: &'a dyn FeeSchedulePort,
    config: &'a CashFlowMpoConfig,
    prices: &'a BTreeMap<InstrumentId, Price>,
    ccy: tantra_core::Currency,
}

impl Pricer<'_> {
    fn line(
        &self,
        instrument: &InstrumentId,
        quantity: Decimal,
    ) -> Result<PlannedBuy, AllocationError> {
        let price = *self
            .prices
            .get(instrument)
            .ok_or_else(|| invalid(format!("missing price for {instrument}")))?;
        let qty = Quantity::try_new(quantity).map_err(core_err)?;
        let kind = self
            .config
            .instrument_kinds
            .get(instrument)
            .copied()
            .unwrap_or(InstrumentKind::Equity);
        let fees = self
            .fee_port
            .estimate_order_fees(&FeeEstimateRequest {
                instrument: instrument.clone(),
                instrument_kind: kind,
                side: OrderSide::Buy,
                price,
                quantity: qty,
                product: self.config.product,
            })
            .map_err(|e| invalid(format!("fee estimation failed: {e}")))?
            .total()
            .map_err(core_err)?;
        if fees.currency() != self.ccy {
            return Err(invalid(format!(
                "fee estimation failed: fees in {} for a {} book",
                fees.currency(),
                self.ccy
            )));
        }
        let fees = fees.amount();
        let notional = mul(quantity, price.value())?;
        Ok(PlannedBuy {
            instrument: instrument.clone(),
            quantity: qty,
            price,
            notional: Money::new(notional, self.ccy),
            fees: Money::new(fees, self.ccy),
        })
    }

    fn spend(lines: &[PlannedBuy]) -> Result<Decimal, AllocationError> {
        let mut total = Decimal::ZERO;
        for l in lines {
            total = add(total, add(l.notional.amount(), l.fees.amount())?)?;
        }
        Ok(total)
    }
}

/// Plan a SIP / periodic-contribution accumulation over `schedule`.
///
/// `step_forecasts` is index-aligned with `schedule.expand(calendar)`.
/// See the module docs for the algorithm.
pub fn multi_period_cashflow_optimize(
    schedule: &CashFlowSchedule,
    calendar: &dyn TradingCalendar,
    initial: &HeldBook,
    step_forecasts: &[CashFlowMpoStep],
    fee_port: &dyn FeeSchedulePort,
    config: &CashFlowMpoConfig,
) -> Result<CashFlowMpoPlan, AllocationError> {
    let ccy = initial.cash.currency();
    if ccy != schedule.initial_capital().currency() {
        return Err(invalid(format!(
            "currency mismatch: book cash is {ccy:?}, schedule is {:?}",
            schedule.initial_capital().currency()
        )));
    }
    if initial.cash.amount() < Decimal::ZERO {
        return Err(invalid("initial cash must be non-negative"));
    }
    for id in initial.holdings.keys() {
        if !config.universe.contains(id) {
            return Err(invalid(format!(
                "held instrument {id} is not in the universe"
            )));
        }
    }
    let events = schedule.expand(calendar).map_err(core_err)?;
    if step_forecasts.len() != events.len() {
        return Err(invalid(format!(
            "expected {} step forecasts, got {}",
            events.len(),
            step_forecasts.len()
        )));
    }
    for step in step_forecasts {
        for id in &config.universe {
            if !step.prices.contains_key(id) {
                return Err(invalid(format!("missing price for {id}")));
            }
        }
    }

    let mut cash = initial.cash.amount();
    let mut holdings: BTreeMap<InstrumentId, Decimal> = initial
        .holdings
        .iter()
        .filter(|(_, q)| q.value() > Decimal::ZERO)
        .map(|(k, q)| (k.clone(), q.value()))
        .collect();

    let mut periods = Vec::with_capacity(events.len());
    let mut total_contributed = Decimal::ZERO;
    let mut total_invested = Decimal::ZERO;
    let mut total_fees = Decimal::ZERO;
    let mut contributions = Vec::with_capacity(events.len());

    for (event, step) in events.iter().zip(step_forecasts) {
        let contribution = event.amount.amount();
        cash = add(cash, contribution)?;
        total_contributed = add(total_contributed, contribution)?;
        contributions.push((event.date_ist, event.amount));
        let cash_available = cash;
        // `as_of` labels the solve with the IST contribution date at 00:00 UTC;
        // the domain math never reads wall-clock time from it.
        let as_of = event.date_ist.and_time(NaiveTime::MIN).and_utc();

        // Values and equity.
        let mut values: BTreeMap<InstrumentId, Decimal> = BTreeMap::new();
        let mut equity = cash;
        for id in &config.universe {
            let qty = holdings.get(id).copied().unwrap_or(Decimal::ZERO);
            let v = mul(qty, step.prices[id].value())?;
            equity = add(equity, v)?;
            values.insert(id.clone(), v);
        }
        let mut current_weights = BTreeMap::new();
        for id in &config.universe {
            let w = if equity.is_zero() {
                Decimal::ZERO
            } else {
                div(values[id], equity)?
            };
            current_weights.insert(id.clone(), w);
        }

        let target = optimize(
            config.objective.clone(),
            &config.constraints,
            &PortfolioState {
                as_of,
                instruments: config.universe.clone(),
                current_weights,
                expected_returns: step.expected_returns.clone(),
                covariance: step.covariance.clone(),
            },
        )?;
        let target_weights: BTreeMap<InstrumentId, Decimal> = config
            .universe
            .iter()
            .map(|id| {
                (
                    id.clone(),
                    target.weights.get(id).copied().unwrap_or(Decimal::ZERO),
                )
            })
            .collect();

        // Anti-accumulation, buy-only split of the available cash. With
        // Σw* = 1 the deficits always cover the cash (ΣD ≥ Σ(T − V) = cash),
        // so the deficit-scaling branch is the live one; the other two only
        // guard a solver result that does not sum to 1. A short target
        // (negative w*) is never bought: a SIP is buy-only.
        let mut deficits: BTreeMap<InstrumentId, Decimal> = BTreeMap::new();
        let mut deficit_sum = Decimal::ZERO;
        for id in &config.universe {
            let t = mul(target_weights[id], equity)?;
            let d = sub(t, values[id])?.max(Decimal::ZERO);
            deficit_sum = add(deficit_sum, d)?;
            deficits.insert(id.clone(), d);
        }
        let mut amounts: BTreeMap<InstrumentId, Decimal> = BTreeMap::new();
        let mut amount_sum = Decimal::ZERO;
        if cash > Decimal::ZERO {
            for id in &config.universe {
                let w = target_weights[id].max(Decimal::ZERO);
                let b = if deficit_sum.is_zero() {
                    mul(w, cash)?
                } else if deficit_sum >= cash {
                    div(mul(deficits[id], cash)?, deficit_sum)?
                } else {
                    add(deficits[id], mul(sub(cash, deficit_sum)?, w)?)?
                };
                amount_sum = add(amount_sum, b)?;
                amounts.insert(id.clone(), b);
            }
        }

        let mut buys: Vec<PlannedBuy> = Vec::new();
        let mut spend = Decimal::ZERO;
        if cash > Decimal::ZERO && amount_sum > Decimal::ZERO {
            let mut p: BTreeMap<InstrumentId, Decimal> = BTreeMap::new();
            let mut psum = Decimal::ZERO;
            for id in &config.universe {
                let v = div(amounts[id], amount_sum)?;
                psum = add(psum, v)?;
                p.insert(id.clone(), v);
            }
            // Put the rounding residue on the largest weight (first on ties).
            let mut largest: Option<&InstrumentId> = None;
            for id in &config.universe {
                if largest.is_none_or(|l| p[id] > p[l]) {
                    largest = Some(id);
                }
            }
            if let Some(l) = largest {
                let residue = sub(Decimal::ONE, psum)?;
                let fixed = add(p[l], residue)?;
                p.insert(l.clone(), fixed);
            }

            let pricer = Pricer {
                fee_port,
                config,
                prices: &step.prices,
                ccy,
            };
            let mut budget = cash;
            let mut accepted = false;
            let mut last: Vec<PlannedBuy> = Vec::new();
            for _ in 0..MAX_FIT_ITERATIONS {
                if budget <= Decimal::ZERO {
                    last = Vec::new();
                    break;
                }
                let qty = allocate_discrete(
                    &TargetWeights {
                        as_of,
                        objective: config.objective.clone(),
                        weights: p.clone(),
                    },
                    Money::new(budget, ccy),
                    &step.prices,
                    &config.lot_sizes,
                )?;
                let mut lines = Vec::new();
                for (id, q) in &qty {
                    if q.value() > Decimal::ZERO {
                        lines.push(pricer.line(id, q.value())?);
                    }
                }
                let s = Pricer::spend(&lines)?;
                if s <= cash {
                    buys = lines;
                    accepted = true;
                    break;
                }
                budget = sub(budget, sub(s, cash)?)?;
                last = lines;
            }
            if !accepted {
                // Greedy removal of one lot from the largest notional line.
                let mut lines = last;
                while Pricer::spend(&lines)? > cash && !lines.is_empty() {
                    let mut idx = 0;
                    for (i, l) in lines.iter().enumerate() {
                        if l.notional.amount() > lines[idx].notional.amount() {
                            idx = i;
                        }
                    }
                    let id = lines[idx].instrument.clone();
                    let lot = config
                        .lot_sizes
                        .get(&id)
                        .map_or(Decimal::ONE, |q| q.value());
                    let remaining = sub(lines[idx].quantity.value(), lot)?;
                    if remaining > Decimal::ZERO {
                        lines[idx] = pricer.line(&id, remaining)?;
                    } else {
                        lines.remove(idx);
                    }
                }
                buys = lines;
            }
            spend = Pricer::spend(&buys)?;
        }

        // Apply.
        let mut period_fees = Decimal::ZERO;
        let mut period_notional = Decimal::ZERO;
        for b in &buys {
            let held = holdings
                .get(&b.instrument)
                .copied()
                .unwrap_or(Decimal::ZERO);
            holdings.insert(b.instrument.clone(), add(held, b.quantity.value())?);
            period_fees = add(period_fees, b.fees.amount())?;
            period_notional = add(period_notional, b.notional.amount())?;
        }
        cash = sub(cash, spend)?;
        total_invested = add(total_invested, period_notional)?;
        total_fees = add(total_fees, period_fees)?;

        let mut book_value = cash;
        for (id, q) in &holdings {
            if let Some(px) = step.prices.get(id) {
                book_value = add(book_value, mul(*q, px.value())?)?;
            }
        }
        periods.push(CashFlowMpoPeriod {
            installment: event.installment,
            kind: event.kind,
            date_ist: event.date_ist,
            contribution: event.amount,
            cash_available: Money::new(cash_available, ccy),
            target_weights,
            buys,
            fees: Money::new(period_fees, ccy),
            cash_carried_forward: Money::new(cash, ccy),
            holdings_after: to_quantities(&holdings)?,
            book_value_after: Money::new(book_value, ccy),
        });
    }

    Ok(CashFlowMpoPlan {
        fee_schedule_id: fee_port.schedule_id().to_string(),
        periods,
        total_contributed: Money::new(total_contributed, ccy),
        total_invested: Money::new(total_invested, ccy),
        total_fees: Money::new(total_fees, ccy),
        final_cash: Money::new(cash, ccy),
        final_holdings: to_quantities(&holdings)?,
        contributions,
    })
}

fn to_quantities(
    holdings: &BTreeMap<InstrumentId, Decimal>,
) -> Result<BTreeMap<InstrumentId, Quantity>, AllocationError> {
    holdings
        .iter()
        .map(|(k, v)| Ok((k.clone(), Quantity::try_new(*v).map_err(core_err)?)))
        .collect()
}
