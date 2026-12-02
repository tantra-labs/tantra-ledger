//! Plan 0007 / gap 0024 — XIRR and TWRR contract tests.

use chrono::NaiveDate;
use rust_decimal::{Decimal, MathematicalOps};
use std::str::FromStr;
use tantra_ledger::performance::{
    Currency, Money, ValuationPoint, XirrError, twrr_series, xirr, xnpv,
};

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn date(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn inr(s: &str) -> Money {
    Money::inr(d(s))
}

fn close(a: Decimal, b: Decimal, tol: &str) {
    assert!((a - b).abs() <= d(tol), "{a} not within {tol} of {b}");
}

#[test]
fn single_deposit_ten_percent() {
    let r = xirr(
        &[(date(2025, 1, 1), inr("100"))],
        (date(2026, 1, 1), inr("110")),
    )
    .unwrap();
    close(r, d("0.10"), "0.000000001");
}

#[test]
fn flat_is_zero() {
    let r = xirr(
        &[(date(2025, 1, 1), inr("1000"))],
        (date(2025, 7, 1), inr("1000")),
    )
    .unwrap();
    close(r, Decimal::ZERO, "0.000000001");
}

#[test]
fn loss_is_negative_twenty_percent() {
    let r = xirr(
        &[(date(2025, 1, 1), inr("1000"))],
        (date(2026, 1, 1), inr("800")),
    )
    .unwrap();
    close(r, d("-0.20"), "0.000000001");
}

fn monthly_dates(n: u32) -> Vec<NaiveDate> {
    (0..n)
        .map(|i| date(2026 + (i / 12) as i32, 1 + i % 12, 5))
        .collect()
}

#[test]
fn sip_24_months_recovers_twelve_percent() {
    let dates = monthly_dates(24);
    let terminal = date(2028, 1, 5);
    let growth = d("1.12");
    let mut tv = Decimal::ZERO;
    let mut total = Decimal::ZERO;
    let mut flows = Vec::new();
    for dt in &dates {
        let amt = d("10000");
        let years = Decimal::from((terminal - *dt).num_days()) / Decimal::from(365);
        tv += amt * growth.checked_powd(years).unwrap();
        total += amt;
        flows.push((*dt, Money::inr(amt)));
    }
    let tvm = (terminal, Money::inr(tv));
    let r = xirr(&flows, tvm).unwrap();
    close(r, d("0.12"), "0.000001");
    let npv = xnpv(r, &flows, tvm).unwrap();
    assert!(npv.abs() <= total * d("0.000001"), "npv {npv}");
}

#[test]
fn mid_way_withdrawal_solves() {
    let flows = [
        (date(2025, 1, 1), inr("1000")),
        (date(2025, 7, 1), inr("-200")),
    ];
    let tvm = (date(2026, 1, 1), inr("900"));
    let r = xirr(&flows, tvm).unwrap();
    let npv = xnpv(r, &flows, tvm).unwrap();
    assert!(npv.abs() <= d("0.000001"), "npv {npv}");
}

#[test]
fn error_cases() {
    let t = (date(2026, 1, 1), inr("110"));
    assert_eq!(xirr(&[], t), Err(XirrError::NoFlows));
    assert_eq!(xnpv(Decimal::ZERO, &[], t), Err(XirrError::NoFlows));

    let mixed = [(date(2025, 1, 1), Money::new(d("100"), Currency::Usd))];
    assert!(matches!(
        xirr(&mixed, t),
        Err(XirrError::CurrencyMismatch { .. })
    ));

    let late = [(date(2026, 6, 1), inr("100"))];
    assert!(matches!(
        xirr(&late, t),
        Err(XirrError::TerminalBeforeFlow { .. })
    ));

    let dep = [(date(2025, 1, 1), inr("100"))];
    assert_eq!(
        xirr(&dep, (date(2026, 1, 1), inr("0"))),
        Err(XirrError::NoSignChange)
    );
}

fn pt(y: i32, m: u32, day: u32, v: &str, f: &str) -> ValuationPoint {
    ValuationPoint {
        date: date(y, m, day),
        market_value: inr(v),
        external_flow: inr(f),
    }
}

#[test]
fn twrr_excludes_deposits() {
    let pts = [
        pt(2025, 1, 1, "100", "100"),
        pt(2025, 1, 2, "110", "0"),
        pt(2025, 1, 3, "199", "100"),
    ];
    let s = twrr_series(&pts).unwrap();
    assert_eq!(s.len(), 3);
    assert_eq!(s[0].1, Decimal::ZERO);
    close(s[1].1, d("0.10"), "0.000000000001");
    close(s[2].1, d("-0.01"), "0.000000000001");
}

#[test]
fn twrr_errors_and_empty() {
    assert_eq!(twrr_series(&[]).unwrap(), vec![]);
    let unsorted = [pt(2025, 1, 2, "100", "0"), pt(2025, 1, 1, "100", "0")];
    assert_eq!(twrr_series(&unsorted), Err(XirrError::Unsorted));
    let zero = [pt(2025, 1, 1, "0", "0"), pt(2025, 1, 2, "50", "0")];
    assert_eq!(
        twrr_series(&zero),
        Err(XirrError::ZeroBaseValue(date(2025, 1, 2)))
    );
    let zero_ok = [pt(2025, 1, 1, "0", "0"), pt(2025, 1, 2, "50", "50")];
    assert_eq!(twrr_series(&zero_ok).unwrap()[1].1, Decimal::ZERO);
}

#[test]
fn long_horizon_catastrophic_loss_is_bracketed() {
    // ₹10 crore → ₹1 over 15 years: (1+r)^-τ at r = -0.99 overflows Decimal,
    // but the true root (1+r)^τ = 1e-8, r ≈ -0.7069, must still be found.
    let flows = [(date(2000, 1, 1), inr("100000000"))];
    let terminal = (date(2015, 1, 1), inr("1"));
    let r = xirr(&flows, terminal).unwrap();
    assert!(r > d("-0.72") && r < d("-0.69"), "r = {r}");
    // (1+r)^τ · 1e8 ≈ 1, checked independently of xnpv.
    let tau = Decimal::from((date(2015, 1, 1) - date(2000, 1, 1)).num_days()) / Decimal::from(365);
    let grown = (Decimal::ONE + r).powd(tau) * d("100000000");
    close(grown, Decimal::ONE, "0.0001");
}

#[test]
fn twrr_rejects_negative_market_value() {
    let points = [pt(2026, 1, 1, "-100", "0"), pt(2026, 2, 1, "-50", "0")];
    assert_eq!(
        twrr_series(&points),
        Err(XirrError::NegativeValue(date(2026, 1, 1)))
    );
}
