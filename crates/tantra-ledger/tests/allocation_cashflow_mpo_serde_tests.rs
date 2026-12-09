//! Serde contract tests for the cash-flow MPO boundary (gap 0026).
//!
//! Golden files live in `tests/golden/`. Set `TANTRA_UPDATE_GOLDEN=1` to
//! regenerate them after an intentional wire change (bump the `_v1` suffix).

use std::collections::BTreeMap;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tantra_core::{
    CashFlowSchedule, CashFlowScheduleParts, ContributionCadence, Currency, Exchange, FeeBreakdown,
    FeeEstimateRequest, FeeProduct, FeeSchedulePort, PortResult,
};
use tantra_ledger::allocation::{
    AllocationError, AllocationObjective, CalendarSpec, CashFlowMpoConfig, CashFlowMpoPlan,
    CashFlowMpoStep, Constraint, HeldBook, InstrumentId, Money, Price, Quantity,
    multi_period_cashflow_optimize, multi_period_cashflow_optimize_spec, validate_covariance,
};

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn id(s: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, s).unwrap()
}

struct FlatFee;
impl FeeSchedulePort for FlatFee {
    fn schedule_id(&self) -> &str {
        "flat-20"
    }
    fn estimate_order_fees(&self, _request: &FeeEstimateRequest) -> PortResult<FeeBreakdown> {
        let mut f = FeeBreakdown::zero(Currency::Inr);
        f.brokerage = Money::inr(d("20"));
        Ok(f)
    }
}

const UNIVERSE: [(&str, &str, &str); 3] = [
    ("AAA", "100", "0.04"),
    ("BBB", "200", "0.04"),
    ("CCC", "50", "0.04"),
];

fn schedule() -> CashFlowSchedule {
    CashFlowSchedule::try_new(CashFlowScheduleParts {
        initial_capital: Money::inr(d("50000")),
        periodic_amount: Some(Money::inr(d("10000"))),
        sizing: None,
        max_installments: None,
        contribution_end_date: None,
        rebalance_after_sip: false,
        cadence: ContributionCadence::MonthlyIstDay { day: 5 },
        installments: 2,
        start_date_ist: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
    })
    .unwrap()
}

fn step() -> CashFlowMpoStep {
    let mut prices = BTreeMap::new();
    let mut expected_returns = BTreeMap::new();
    let mut covariance: BTreeMap<InstrumentId, BTreeMap<InstrumentId, Decimal>> = BTreeMap::new();
    for (name, px, var) in UNIVERSE {
        prices.insert(id(name), Price::from_rupees(px).unwrap());
        expected_returns.insert(id(name), d("0.08"));
        let row = UNIVERSE
            .iter()
            .map(|(o, _, _)| (id(o), if *o == name { d(var) } else { d("0") }))
            .collect();
        covariance.insert(id(name), row);
    }
    CashFlowMpoStep {
        prices,
        expected_returns,
        covariance,
    }
}

fn config() -> CashFlowMpoConfig {
    let mut lot_sizes = BTreeMap::new();
    lot_sizes.insert(id("CCC"), Quantity::from_u64(5));
    CashFlowMpoConfig {
        objective: AllocationObjective::RiskParity,
        constraints: vec![Constraint::WeightBounds {
            instrument: id("AAA"),
            min: d("0"),
            max: d("0.6"),
        }],
        universe: UNIVERSE.iter().map(|(n, _, _)| id(n)).collect(),
        lot_sizes,
        instrument_kinds: BTreeMap::new(),
        product: FeeProduct::Delivery,
    }
}

fn book() -> HeldBook {
    let mut holdings = BTreeMap::new();
    holdings.insert(id("AAA"), Quantity::from_u64(10));
    HeldBook {
        holdings,
        cash: Money::zero(Currency::Inr),
    }
}

/// Full request document: everything but the fee port.
#[derive(Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    calendar: CalendarSpec,
    initial: HeldBook,
    steps: Vec<CashFlowMpoStep>,
    config: CashFlowMpoConfig,
}

fn request() -> Request {
    Request {
        calendar: CalendarSpec::sat_sun(),
        initial: book(),
        steps: vec![step(), step(), step()],
        config: config(),
    }
}

fn golden_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

fn check_golden<T: Serialize + DeserializeOwned>(name: &str, value: &T) {
    let actual = serde_json::to_string_pretty(value).unwrap() + "\n";
    let path = golden_path(name);
    if std::env::var_os("TANTRA_UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &actual).unwrap();
    }
    let golden = std::fs::read_to_string(&path).unwrap();
    assert_eq!(actual, golden, "golden mismatch for {name}");
    // deserialize -> serialize identity.
    let back: T = serde_json::from_str(&golden).unwrap();
    assert_eq!(serde_json::to_string_pretty(&back).unwrap() + "\n", golden);
}

#[test]
fn request_matches_golden_and_round_trips() {
    check_golden("allocation_cashflow_mpo_request_v1.json", &request());
}

#[test]
fn plan_matches_golden_and_round_trips() {
    let req = request();
    let plan = multi_period_cashflow_optimize_spec(
        &schedule(),
        &req.calendar,
        &req.initial,
        &req.steps,
        &FlatFee,
        &req.config,
    )
    .unwrap();
    check_golden("allocation_cashflow_mpo_plan_v1.json", &plan);
    let json = serde_json::to_string(&plan).unwrap();
    let back: CashFlowMpoPlan = serde_json::from_str(&json).unwrap();
    assert_eq!(back, plan);
}

#[test]
fn spec_entry_point_equals_calendar_entry_point() {
    struct Cal;
    impl tantra_core::TradingCalendar for Cal {
        fn is_trading_day(&self, date: NaiveDate) -> bool {
            use chrono::Datelike;
            !matches!(date.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun)
        }
        fn is_holiday(&self, _d: NaiveDate) -> bool {
            false
        }
        fn holidays(&self) -> Vec<NaiveDate> {
            Vec::new()
        }
        fn timezone_offset(&self) -> chrono::FixedOffset {
            chrono::FixedOffset::east_opt(19_800).unwrap()
        }
        fn sessions_for_date(&self, _d: NaiveDate) -> Vec<tantra_core::SessionWindow> {
            Vec::new()
        }
    }
    let req = request();
    let a = multi_period_cashflow_optimize(
        &schedule(),
        &Cal,
        &req.initial,
        &req.steps,
        &FlatFee,
        &req.config,
    )
    .unwrap();
    let b = multi_period_cashflow_optimize_spec(
        &schedule(),
        &req.calendar,
        &req.initial,
        &req.steps,
        &FlatFee,
        &req.config,
    )
    .unwrap();
    assert_eq!(a, b);
}

#[test]
fn calendar_spec_holiday_shifts_dates() {
    let req = request();
    let plain = multi_period_cashflow_optimize_spec(
        &schedule(),
        &req.calendar,
        &req.initial,
        &req.steps,
        &FlatFee,
        &req.config,
    )
    .unwrap();
    let mut cal = CalendarSpec::sat_sun();
    cal.holidays.push(plain.periods[0].date_ist);
    let shifted = multi_period_cashflow_optimize_spec(
        &schedule(),
        &cal,
        &req.initial,
        &req.steps,
        &FlatFee,
        &req.config,
    )
    .unwrap();
    assert_ne!(plain.periods[0].date_ist, shifted.periods[0].date_ist);
}

fn with_extra(mut v: Value, path: &[&str]) -> Value {
    let mut cur = &mut v;
    for p in path {
        cur = match p.parse::<usize>() {
            Ok(i) => &mut cur[i],
            Err(_) => &mut cur[*p],
        };
    }
    cur.as_object_mut()
        .unwrap()
        .insert("bogus".into(), Value::Bool(true));
    v
}

#[test]
fn unknown_fields_are_rejected_on_inputs() {
    let base = serde_json::to_value(request()).unwrap();
    for path in [
        vec![],
        vec!["calendar"],
        vec!["initial"],
        vec!["config"],
        vec!["steps", "0"],
        vec!["config", "constraints", "0"],
        vec!["config", "lot_sizes", "0"],
    ] {
        let doc = with_extra(base.clone(), &path);
        assert!(
            serde_json::from_value::<Request>(doc).is_err(),
            "accepted unknown field at {path:?}"
        );
    }
}

#[test]
fn duplicate_instrument_entries_are_rejected() {
    let mut doc = serde_json::to_value(request()).unwrap();
    let prices = doc["steps"][0]["prices"].as_array_mut().unwrap();
    let first = prices[0].clone();
    prices.push(first);
    assert!(serde_json::from_value::<Request>(doc).is_err());
}

#[test]
fn valid_covariance_passes_validation() {
    let universe = config().universe;
    validate_covariance(&step().covariance, &universe).unwrap();
}

#[test]
fn asymmetric_covariance_is_rejected() {
    let universe = config().universe;
    let mut cov = step().covariance;
    cov.get_mut(&id("AAA"))
        .unwrap()
        .insert(id("BBB"), d("0.01"));
    assert!(matches!(
        validate_covariance(&cov, &universe),
        Err(AllocationError::InvalidArgument(m)) if m.contains("symmetric")
    ));
}

#[test]
fn misaligned_covariance_is_rejected() {
    let universe = config().universe;
    // Missing row.
    let mut cov = step().covariance;
    cov.remove(&id("CCC"));
    assert!(matches!(
        validate_covariance(&cov, &universe),
        Err(AllocationError::InvalidArgument(_))
    ));
    // Missing column in one row.
    let mut cov = step().covariance;
    cov.get_mut(&id("AAA")).unwrap().remove(&id("CCC"));
    assert!(matches!(
        validate_covariance(&cov, &universe),
        Err(AllocationError::InvalidArgument(_))
    ));
    // Extra instrument outside the universe.
    let mut cov = step().covariance;
    for row in cov.values_mut() {
        row.insert(id("ZZZ"), d("0"));
    }
    cov.insert(id("ZZZ"), BTreeMap::new());
    assert!(matches!(
        validate_covariance(&cov, &universe),
        Err(AllocationError::InvalidArgument(_))
    ));
}
