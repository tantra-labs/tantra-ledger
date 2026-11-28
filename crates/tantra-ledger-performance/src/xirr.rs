//! Money-weighted (XIRR) and time-weighted (TWRR) returns in exact `Decimal`.
//!
//! Plan 0007 / gap 0024 — evaluating a 24 x Rs 10,000 SIP, where capital enters
//! the portfolio gradually, needs a return measure that respects *when* money
//! was invested. [`xirr`] gives the annualized money-weighted return;
//! [`twrr_series`] gives the cumulative time-weighted return, which strips out
//! the timing of external flows. The flow schedule pairs with
//! `tantra-ledger-allocation::CashFlowMpoPlan::contributions`.
//!
//! # Sign convention
//!
//! Flows are dated contributions *into* the portfolio: positive = deposit,
//! negative = withdrawal. The terminal value is the dated portfolio value at
//! the end. Internally the investor view is used: every deposit is an outflow
//! (`-CF`) and the terminal value an inflow.
//!
//! # Day count and algorithm
//!
//! ACT/365: `tau = days since the earliest flow / 365`. The discount factor
//! `(1+r)^(-tau)` is `exp(-tau * ln(1+r))` using checked decimal
//! transcendental functions. The root of `xnpv(r) = 0` is bracketed in
//! `[-0.99, 1]` (hi extended up to 8 doublings), found by deterministic
//! bisection and polished with a few damped Newton steps. Result is rounded to
//! 12 dp.
//!
//! For negative rates the discount factors `(1+r)^(-tau)` grow without bound
//! and a long-horizon catastrophic loss would overflow `Decimal` near
//! `r = -0.99`. The bracket and bisection therefore work on a *sign-equivalent*
//! NPV: for `r < 0` the sum is scaled by the positive factor
//! `(1+r)^(tau_max)`, i.e. `sum_k a_k (1+r)^(tau_max - tau_k)`, whose factors
//! are all `<= 1`. It has the same sign and the same roots as the true NPV.
//!
//! # Zero floats
//!
//! All arithmetic is checked `rust_decimal::Decimal`; overflow maps to
//! [`XirrError::Overflow`].

use chrono::NaiveDate;
use rust_decimal::{Decimal, MathematicalOps};
use serde::{Deserialize, Serialize};
use tantra_core::{Currency, Money};

/// Errors from XIRR / TWRR computation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum XirrError {
    #[error("no cash flows supplied")]
    NoFlows,
    #[error("cash flows mix currencies: {left} vs {right}")]
    CurrencyMismatch { left: Currency, right: Currency },
    #[error("terminal value date {terminal} precedes a cash flow on {flow}")]
    TerminalBeforeFlow {
        terminal: NaiveDate,
        flow: NaiveDate,
    },
    #[error("cash flows do not change sign; no internal rate of return exists")]
    NoSignChange,
    #[error("no root bracketed in the supported rate range")]
    NotBracketed,
    #[error("valuation points are not strictly increasing by date")]
    Unsorted,
    #[error("sub-period starts from zero value but ends non-zero on {0}")]
    ZeroBaseValue(NaiveDate),
    #[error("negative market value on {0}; time-weighted return is undefined")]
    NegativeValue(NaiveDate),
    #[error("decimal arithmetic overflow")]
    Overflow,
}

/// One end-of-day valuation of a portfolio for [`twrr_series`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValuationPoint {
    pub date: NaiveDate,
    /// End-of-day value, after that day's flow.
    pub market_value: Money,
    /// Net external flow that day (+ deposit, - withdrawal).
    pub external_flow: Money,
}

/// Validated investor-view terms: `(tau, signed amount)`.
struct Prepared {
    terms: Vec<(Decimal, Decimal)>,
}

fn prepare(
    flows: &[(NaiveDate, Money)],
    terminal_value: (NaiveDate, Money),
) -> Result<Prepared, XirrError> {
    let first = flows.first().ok_or(XirrError::NoFlows)?;
    let currency = first.1.currency();
    let mut earliest = first.0;
    for (date, money) in flows {
        if money.currency() != currency {
            return Err(XirrError::CurrencyMismatch {
                left: currency,
                right: money.currency(),
            });
        }
        earliest = earliest.min(*date);
    }
    if terminal_value.1.currency() != currency {
        return Err(XirrError::CurrencyMismatch {
            left: currency,
            right: terminal_value.1.currency(),
        });
    }
    for (date, _) in flows {
        if terminal_value.0 < *date {
            return Err(XirrError::TerminalBeforeFlow {
                terminal: terminal_value.0,
                flow: *date,
            });
        }
    }
    let days_in_year = Decimal::from(365);
    let tau =
        |date: NaiveDate| -> Decimal { Decimal::from((date - earliest).num_days()) / days_in_year };
    let mut terms = Vec::with_capacity(flows.len() + 1);
    for (date, money) in flows {
        terms.push((tau(*date), -money.amount()));
    }
    terms.push((tau(terminal_value.0), terminal_value.1.amount()));
    Ok(Prepared { terms })
}

/// Below this exponent `e^x < 1e-28`, the smallest positive `Decimal`.
const EXP_UNDERFLOW: Decimal = Decimal::from_parts(66, 0, 0, true, 0);

/// `e^x` that underflows to zero instead of failing: `checked_exp` computes a
/// very negative power as `1 / e^|x|` and returns `None` once `e^|x|`
/// overflows, although the true value is simply below decimal resolution.
fn exp_or_zero(x: Decimal) -> Option<Decimal> {
    if x < EXP_UNDERFLOW {
        Some(Decimal::ZERO)
    } else {
        x.checked_exp()
    }
}

/// `(1+rate)^(-tau)`, or `None` on domain error / overflow.
fn discount(rate: Decimal, tau: Decimal) -> Option<Decimal> {
    let base = Decimal::ONE.checked_add(rate)?;
    if base <= Decimal::ZERO {
        return None;
    }
    let exponent = tau.checked_mul(base.checked_ln()?)?;
    exp_or_zero(-exponent)
}

impl Prepared {
    fn eval(&self, rate: Decimal) -> Option<Decimal> {
        let mut sum = Decimal::ZERO;
        for (tau, amount) in &self.terms {
            let term = amount.checked_mul(discount(rate, *tau)?)?;
            sum = sum.checked_add(term)?;
        }
        Some(sum)
    }

    /// A value with the same sign (and the same zeros) as `eval(rate)` that
    /// cannot overflow for `-1 < rate < 0` (see the module docs).
    fn eval_sign(&self, rate: Decimal) -> Option<Decimal> {
        if rate >= Decimal::ZERO {
            return self.eval(rate);
        }
        let base = Decimal::ONE.checked_add(rate)?;
        if base <= Decimal::ZERO {
            return None;
        }
        let ln_base = base.checked_ln()?;
        let tau_max = self
            .terms
            .iter()
            .map(|(tau, _)| *tau)
            .max()
            .unwrap_or(Decimal::ZERO);
        let mut sum = Decimal::ZERO;
        for (tau, amount) in &self.terms {
            // (1+r)^(tau_max - tau) = exp((tau_max - tau)·ln(1+r)) <= 1.
            let factor = exp_or_zero(tau_max.checked_sub(*tau)?.checked_mul(ln_base)?)?;
            sum = sum.checked_add(amount.checked_mul(factor)?)?;
        }
        Some(sum)
    }
}

/// Net present value at annual `rate` (ACT/365), investor view:
/// `sum_k -CF_k (1+r)^(-tau_k) + TV (1+r)^(-tau_T)`, `tau` = days since the
/// earliest flow / 365.
pub fn xnpv(
    rate: Decimal,
    flows: &[(NaiveDate, Money)],
    terminal_value: (NaiveDate, Money),
) -> Result<Decimal, XirrError> {
    prepare(flows, terminal_value)?
        .eval(rate)
        .ok_or(XirrError::Overflow)
}

/// Annualized money-weighted return `r` with `xnpv(r) = 0`, rounded to 12 dp.
pub fn xirr(
    flows: &[(NaiveDate, Money)],
    terminal_value: (NaiveDate, Money),
) -> Result<Decimal, XirrError> {
    let p = prepare(flows, terminal_value)?;
    let has_pos = p.terms.iter().any(|(_, a)| *a > Decimal::ZERO);
    let has_neg = p.terms.iter().any(|(_, a)| *a < Decimal::ZERO);
    if !(has_pos && has_neg) {
        return Err(XirrError::NoSignChange);
    }
    let two = Decimal::from(2);

    // Signs only drive the bracket and bisection, via the overflow-free
    // sign-equivalent NPV, so the low endpoint stays at -0.99.
    let mut lo = Decimal::new(-99, 2);
    let mut f_lo = p.eval_sign(lo).ok_or(XirrError::Overflow)?;

    let mut hi = Decimal::ONE;
    let mut f_hi = None;
    for _ in 0..=8 {
        if let Some(v) = p.eval_sign(hi) {
            f_hi = Some(v);
            break;
        }
        hi = hi.checked_div(two).ok_or(XirrError::Overflow)?;
    }
    let mut f_hi = f_hi.ok_or(XirrError::NotBracketed)?;

    if f_lo.is_zero() {
        return Ok(lo.round_dp(12));
    }
    if f_hi.is_zero() {
        return Ok(hi.round_dp(12));
    }
    let mut doublings = 0;
    while f_lo.is_sign_negative() == f_hi.is_sign_negative() {
        if doublings >= 8 {
            return Err(XirrError::NotBracketed);
        }
        doublings += 1;
        hi = hi.checked_mul(two).ok_or(XirrError::NotBracketed)?;
        f_hi = p.eval_sign(hi).ok_or(XirrError::NotBracketed)?;
        if f_hi.is_zero() {
            return Ok(hi.round_dp(12));
        }
    }

    let tol = Decimal::new(1, 15);
    for _ in 0..200 {
        let width = hi.checked_sub(lo).ok_or(XirrError::Overflow)?;
        if width < tol {
            break;
        }
        let mid = lo
            .checked_add(width.checked_div(two).ok_or(XirrError::Overflow)?)
            .ok_or(XirrError::Overflow)?;
        let f_mid = p.eval_sign(mid).ok_or(XirrError::Overflow)?;
        if f_mid.is_zero() {
            return Ok(mid.round_dp(12));
        }
        if f_mid.is_sign_negative() == f_lo.is_sign_negative() {
            lo = mid;
            f_lo = f_mid;
        } else {
            hi = mid;
        }
    }

    let mut r = lo
        .checked_add(hi)
        .and_then(|s| s.checked_div(two))
        .ok_or(XirrError::Overflow)?;
    let h = Decimal::new(1, 9);
    for _ in 0..8 {
        let Some(f) = p.eval(r) else { break };
        let Some(up) = r.checked_add(h).and_then(|x| p.eval(x)) else {
            break;
        };
        let Some(dn) = r.checked_sub(h).and_then(|x| p.eval(x)) else {
            break;
        };
        let Some(deriv) = up
            .checked_sub(dn)
            .and_then(|d| d.checked_div(h.checked_mul(two)?))
        else {
            break;
        };
        if deriv.is_zero() {
            break;
        }
        let Some(next) = f.checked_div(deriv).and_then(|s| r.checked_sub(s)) else {
            break;
        };
        if next < lo || next > hi {
            break;
        }
        match p.eval(next) {
            Some(fn_next) if fn_next.abs() < f.abs() => r = next,
            _ => break,
        }
    }
    Ok(r.round_dp(12))
}

/// Cumulative time-weighted return after each point (first point = 0):
/// `r_k = (V_k - F_k) / V_{k-1} - 1`, cumulative = `prod(1 + r_k) - 1`.
pub fn twrr_series(points: &[ValuationPoint]) -> Result<Vec<(NaiveDate, Decimal)>, XirrError> {
    let Some(first) = points.first() else {
        return Ok(Vec::new());
    };
    let currency = first.market_value.currency();
    for p in points {
        for c in [p.market_value.currency(), p.external_flow.currency()] {
            if c != currency {
                return Err(XirrError::CurrencyMismatch {
                    left: currency,
                    right: c,
                });
            }
        }
    }
    if points.windows(2).any(|w| w[1].date <= w[0].date) {
        return Err(XirrError::Unsorted);
    }
    let mut out = Vec::with_capacity(points.len());
    out.push((first.date, Decimal::ZERO));
    let mut growth = Decimal::ONE;
    if let Some(p) = points
        .iter()
        .find(|p| p.market_value.amount() < Decimal::ZERO)
    {
        return Err(XirrError::NegativeValue(p.date));
    }
    for w in points.windows(2) {
        let (prev, cur) = (&w[0], &w[1]);
        let base = prev.market_value.amount();
        let end = cur
            .market_value
            .amount()
            .checked_sub(cur.external_flow.amount())
            .ok_or(XirrError::Overflow)?;
        let factor = if base.is_zero() {
            if end.is_zero() {
                Decimal::ONE
            } else {
                return Err(XirrError::ZeroBaseValue(cur.date));
            }
        } else {
            end.checked_div(base).ok_or(XirrError::Overflow)?
        };
        growth = growth.checked_mul(factor).ok_or(XirrError::Overflow)?;
        let cumulative = growth
            .checked_sub(Decimal::ONE)
            .ok_or(XirrError::Overflow)?;
        out.push((cur.date, cumulative.round_dp(12)));
    }
    Ok(out)
}
