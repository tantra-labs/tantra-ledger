//! Tests for the cash-flow (SIP) multi-period allocator (plan 0007 / gap 0024).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, NaiveDate, Weekday};
use rust_decimal::Decimal;
use tantra_core::{
    CashFlowKind, CashFlowSchedule, CashFlowScheduleParts, ContributionCadence, Currency, Exchange,
    FeeBreakdown, FeeEstimateRequest, FeeProduct, FeeSchedulePort, PortError, PortResult,
    SessionWindow, TradingCalendar,
};
use tantra_ledger::allocation::{
    AllocationError, AllocationObjective, CashFlowMpoConfig, CashFlowMpoPlan, CashFlowMpoStep,
    Constraint, GROUP_TOLERANCE, HeldBook, InstrumentId, Money, Price, Quantity,
    multi_period_cashflow_optimize,
};

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn id(s: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, s).unwrap()
}

struct WeekdayCalendar;
impl TradingCalendar for WeekdayCalendar {
    fn is_trading_day(&self, date: NaiveDate) -> bool {
        !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
    }
    fn is_holiday(&self, _date: NaiveDate) -> bool {
        false
    }
    fn holidays(&self) -> Vec<NaiveDate> {
        Vec::new()
    }
    fn timezone_offset(&self) -> chrono::FixedOffset {
        chrono::FixedOffset::east_opt(19_800).unwrap()
    }
    fn sessions_for_date(&self, _date: NaiveDate) -> Vec<SessionWindow> {
        Vec::new()
    }
}

struct FlatFee;
impl FeeSchedulePort for FlatFee {
    fn schedule_id(&self) -> &str {
        "flat-20"
    }
    fn estimate_order_fees(&self, request: &FeeEstimateRequest) -> PortResult<FeeBreakdown> {
        let _ = request;
        let mut f = FeeBreakdown::zero(Currency::Inr);
        f.brokerage = Money::inr(d("20"));
        Ok(f)
    }
}

struct ZeroFee;
impl FeeSchedulePort for ZeroFee {
    fn schedule_id(&self) -> &str {
        "zero"
    }
    fn estimate_order_fees(&self, _request: &FeeEstimateRequest) -> PortResult<FeeBreakdown> {
        Ok(FeeBreakdown::zero(Currency::Inr))
    }
}

struct FailingFee;
impl FeeSchedulePort for FailingFee {
    fn schedule_id(&self) -> &str {
        "failing"
    }
    fn estimate_order_fees(&self, _request: &FeeEstimateRequest) -> PortResult<FeeBreakdown> {
        Err(PortError::CalculationFailed("boom".into()))
    }
}

/// Returns fees in USD for an INR book: must be rejected, never relabelled.
struct ForeignCurrencyFee;
impl FeeSchedulePort for ForeignCurrencyFee {
    fn schedule_id(&self) -> &str {
        "usd"
    }
    fn estimate_order_fees(&self, _request: &FeeEstimateRequest) -> PortResult<FeeBreakdown> {
        let mut fees = FeeBreakdown::zero(Currency::Usd);
        fees.brokerage = Money::new(d("20"), Currency::Usd);
        Ok(fees)
    }
}

fn schedule(initial: &str, amount: &str, n: u16) -> CashFlowSchedule {
    CashFlowSchedule::try_new(CashFlowScheduleParts {
        initial_capital: Money::inr(d(initial)),
        periodic_amount: Some(Money::inr(d(amount))),
        sizing: None,
        max_installments: None,
        contribution_end_date: None,
        rebalance_after_sip: false,
        cadence: ContributionCadence::MonthlyIstDay { day: 5 },
        installments: n,
        start_date_ist: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
    })
    .unwrap()
}

fn step(universe: &[(&str, &str, &str)]) -> CashFlowMpoStep {
    let mut prices = BTreeMap::new();
    let mut expected_returns = BTreeMap::new();
    let mut covariance: BTreeMap<InstrumentId, BTreeMap<InstrumentId, Decimal>> = BTreeMap::new();
    for (name, px, var) in universe {
        prices.insert(id(name), Price::from_rupees(px).unwrap());
        expected_returns.insert(id(name), d("0.08"));
        let mut row = BTreeMap::new();
        for (other, _, _) in universe {
            row.insert(id(other), if other == name { d(var) } else { d("0") });
        }
        covariance.insert(id(name), row);
    }
    CashFlowMpoStep {
        prices,
        expected_returns,
        covariance,
    }
}

const TRIO: [(&str, &str, &str); 3] = [
    ("AAA", "100", "0.04"),
    ("BBB", "200", "0.04"),
    ("CCC", "50", "0.04"),
];

fn config(names: &[&str]) -> CashFlowMpoConfig {
    CashFlowMpoConfig {
        objective: AllocationObjective::RiskParity,
        constraints: Vec::new(),
        universe: names.iter().map(|n| id(n)).collect(),
        lot_sizes: BTreeMap::new(),
        instrument_kinds: BTreeMap::new(),
        product: FeeProduct::Delivery,
    }
}

fn empty_book() -> HeldBook {
    HeldBook {
        holdings: BTreeMap::new(),
        cash: Money::zero(Currency::Inr),
    }
}

fn run(
    sched: &CashFlowSchedule,
    book: &HeldBook,
    steps: &[CashFlowMpoStep],
    fee: &dyn FeeSchedulePort,
    cfg: &CashFlowMpoConfig,
) -> Result<CashFlowMpoPlan, AllocationError> {
    multi_period_cashflow_optimize(sched, &WeekdayCalendar, book, steps, fee, cfg)
}

fn trio_steps(n: usize) -> Vec<CashFlowMpoStep> {
    (0..n).map(|_| step(&TRIO)).collect()
}

#[test]
fn sip_24_months_conserves_cash() {
    let sched = schedule("0", "10000", 24);
    let plan = run(
        &sched,
        &empty_book(),
        &trio_steps(24),
        &ZeroFee,
        &config(&["AAA", "BBB", "CCC"]),
    )
    .unwrap();
    assert_eq!(plan.periods.len(), 24);
    assert_eq!(plan.fee_schedule_id, "zero");
    assert_eq!(plan.contributions.len(), 24);
    for p in &plan.periods {
        assert!(p.cash_carried_forward.amount() >= Decimal::ZERO);
    }
    assert_eq!(
        plan.total_contributed.amount(),
        plan.total_invested.amount() + plan.total_fees.amount() + plan.final_cash.amount()
    );
    assert_eq!(plan.total_contributed.amount(), d("240000"));
    let mut sum: BTreeMap<InstrumentId, Decimal> = BTreeMap::new();
    for p in &plan.periods {
        for b in &p.buys {
            *sum.entry(b.instrument.clone()).or_default() += b.quantity.value();
        }
    }
    let fin: BTreeMap<InstrumentId, Decimal> = plan
        .final_holdings
        .iter()
        .map(|(k, v)| (k.clone(), v.value()))
        .collect();
    assert_eq!(sum, fin);
}

#[test]
fn initial_capital_is_first_period() {
    let sched = schedule("100000", "10000", 3);
    let plan = run(
        &sched,
        &empty_book(),
        &trio_steps(4),
        &ZeroFee,
        &config(&["AAA", "BBB", "CCC"]),
    )
    .unwrap();
    assert_eq!(plan.periods.len(), 4);
    assert_eq!(plan.periods[0].kind, CashFlowKind::Initial);
    assert_eq!(plan.periods[0].installment, 0);
    assert_eq!(plan.periods[1].kind, CashFlowKind::Periodic);
    assert_eq!(plan.total_contributed.amount(), d("130000"));
}

#[test]
fn carry_forward_until_one_share_affordable() {
    let sched = schedule("0", "10000", 2);
    let steps = vec![
        step(&[("AAA", "15000", "0.04")]),
        step(&[("AAA", "15000", "0.04")]),
    ];
    let plan = run(&sched, &empty_book(), &steps, &ZeroFee, &config(&["AAA"])).unwrap();
    assert!(plan.periods[0].buys.is_empty());
    assert_eq!(plan.periods[0].cash_carried_forward.amount(), d("10000"));
    assert_eq!(plan.periods[1].buys.len(), 1);
    assert_eq!(plan.periods[1].buys[0].quantity.value(), d("1"));
    assert_eq!(plan.periods[1].cash_carried_forward.amount(), d("5000"));
}

#[test]
fn never_buys_overweight_instrument() {
    let sched = schedule("0", "10000", 6);
    let mut holdings = BTreeMap::new();
    holdings.insert(id("AAA"), Quantity::from_u64(1000)); // 100,000 of AAA
    let book = HeldBook {
        holdings,
        cash: Money::zero(Currency::Inr),
    };
    let plan = run(
        &sched,
        &book,
        &trio_steps(6),
        &ZeroFee,
        &config(&["AAA", "BBB", "CCC"]),
    )
    .unwrap();
    for p in &plan.periods {
        assert!(
            p.buys.iter().all(|b| b.instrument != id("AAA")),
            "bought overweight AAA"
        );
        assert!(!p.buys.is_empty());
    }
}

#[test]
fn flat_fee_charged_per_line_and_cash_never_negative() {
    let sched = schedule("0", "10000", 12);
    let plan = run(
        &sched,
        &empty_book(),
        &trio_steps(12),
        &FlatFee,
        &config(&["AAA", "BBB", "CCC"]),
    )
    .unwrap();
    let lines: usize = plan.periods.iter().map(|p| p.buys.len()).sum();
    assert!(lines > 0);
    assert_eq!(plan.total_fees.amount(), Decimal::from(20 * lines as u64));
    for p in &plan.periods {
        assert!(p.cash_carried_forward.amount() >= Decimal::ZERO);
    }
    assert_eq!(
        plan.total_contributed.amount(),
        plan.total_invested.amount() + plan.total_fees.amount() + plan.final_cash.amount()
    );
}

#[test]
fn group_bounds_respected() {
    let sched = schedule("0", "10000", 4);
    let mut cfg = config(&["AAA", "BBB", "CCC"]);
    let members: BTreeSet<InstrumentId> = [id("AAA"), id("BBB")].into_iter().collect();
    cfg.constraints.push(Constraint::GroupBounds {
        group_name: "grp".into(),
        members,
        min: d("0"),
        max: d("0.5"),
    });
    let plan = run(&sched, &empty_book(), &trio_steps(4), &ZeroFee, &cfg).unwrap();
    for p in &plan.periods {
        let s = p.target_weights[&id("AAA")] + p.target_weights[&id("BBB")];
        assert!(s <= d("0.5") + GROUP_TOLERANCE, "group weight {s}");
    }
}

#[test]
fn invalid_inputs_are_rejected() {
    let sched = schedule("0", "10000", 3);
    let cfg = config(&["AAA", "BBB", "CCC"]);
    let invalid = |r: Result<CashFlowMpoPlan, AllocationError>| {
        assert!(
            matches!(r, Err(AllocationError::InvalidArgument(_))),
            "{r:?}"
        );
    };

    // Step count mismatch.
    invalid(run(&sched, &empty_book(), &trio_steps(2), &ZeroFee, &cfg));

    // Missing price.
    let mut steps = trio_steps(3);
    steps[1].prices.remove(&id("BBB"));
    invalid(run(&sched, &empty_book(), &steps, &ZeroFee, &cfg));

    // Held instrument outside universe.
    let mut holdings = BTreeMap::new();
    holdings.insert(id("ZZZ"), Quantity::from_u64(1));
    let book = HeldBook {
        holdings,
        cash: Money::zero(Currency::Inr),
    };
    invalid(run(&sched, &book, &trio_steps(3), &ZeroFee, &cfg));

    // Currency mismatch.
    let book = HeldBook {
        holdings: BTreeMap::new(),
        cash: Money::zero(Currency::Usd),
    };
    invalid(run(&sched, &book, &trio_steps(3), &ZeroFee, &cfg));

    // Failing fee port.
    invalid(run(
        &sched,
        &empty_book(),
        &trio_steps(3),
        &FailingFee,
        &cfg,
    ));

    // Fee port answering in another currency.
    invalid(run(
        &sched,
        &empty_book(),
        &trio_steps(3),
        &ForeignCurrencyFee,
        &cfg,
    ));
}

#[test]
fn deterministic() {
    let sched = schedule("50000", "10000", 6);
    let cfg = config(&["AAA", "BBB", "CCC"]);
    let a = run(&sched, &empty_book(), &trio_steps(7), &FlatFee, &cfg).unwrap();
    let b = run(&sched, &empty_book(), &trio_steps(7), &FlatFee, &cfg).unwrap();
    assert_eq!(a, b);
}
