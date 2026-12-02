//! Group (sector / underlying) bound constraints — plan 0007 / gap 0023.

use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};
use tantra_core::Exchange;
use tantra_ledger::allocation::{
    AllocationError, AllocationObjective, Constraint, GROUP_TOLERANCE, InstrumentId, MpoConfig,
    PortfolioState, multi_period_optimize, optimize, prepare_constraints, project_box_simplex,
    project_group_box_simplex,
};

const TOL: Decimal = Decimal::from_parts(1, 0, 0, false, 9);

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn instrument(s: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, s).unwrap()
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single().unwrap()
}

fn ids() -> Vec<InstrumentId> {
    ["A", "B", "C", "D"].iter().map(|s| instrument(s)).collect()
}

fn state() -> PortfolioState {
    let instruments = ids();
    let vars = ["0.04", "0.04", "0.09", "0.09"];
    let rets = ["0.12", "0.11", "0.08", "0.07"];
    let mut expected_returns = BTreeMap::new();
    let mut covariance = BTreeMap::new();
    for (i, a) in instruments.iter().enumerate() {
        expected_returns.insert(a.clone(), d(rets[i]));
        let mut row = BTreeMap::new();
        for (j, b) in instruments.iter().enumerate() {
            row.insert(b.clone(), if i == j { d(vars[i]) } else { d("0.005") });
        }
        covariance.insert(a.clone(), row);
    }
    let current_weights = instruments.iter().map(|i| (i.clone(), d("0.25"))).collect();
    PortfolioState {
        as_of: now(),
        instruments,
        current_weights,
        expected_returns,
        covariance,
    }
}

fn group(name: &str, members: &[&str], min: &str, max: &str) -> Constraint {
    Constraint::GroupBounds {
        group_name: name.into(),
        members: members
            .iter()
            .map(|s| instrument(s))
            .collect::<BTreeSet<_>>(),
        min: d(min),
        max: d(max),
    }
}

fn gsum(w: &BTreeMap<InstrumentId, Decimal>, members: &[&str]) -> Decimal {
    members.iter().map(|m| w[&instrument(m)]).sum()
}

fn check_basic(w: &BTreeMap<InstrumentId, Decimal>) {
    let total: Decimal = w.values().copied().sum();
    assert!((total - Decimal::ONE).abs() <= TOL, "sum {total}");
    assert!(w.values().all(|x| *x >= -TOL && *x <= Decimal::ONE + TOL));
}

#[test]
fn group_cap_honored_by_risk_parity_and_mean_variance() {
    let st = state();
    let cs = [group("fin", &["A", "B"], "0", "0.3")];
    for obj in [
        AllocationObjective::RiskParity,
        AllocationObjective::MeanVariance {
            risk_free_rate: d("0.02"),
        },
    ] {
        let w = optimize(obj, &cs, &st).unwrap().weights;
        check_basic(&w);
        assert!(gsum(&w, &["A", "B"]) <= d("0.3") + GROUP_TOLERANCE);
    }
}

#[test]
fn group_floor_honored() {
    let st = state();
    let cs = [group("low", &["C", "D"], "0.6", "1")];
    for obj in [
        AllocationObjective::RiskParity,
        AllocationObjective::MeanVariance {
            risk_free_rate: d("0.02"),
        },
    ] {
        let w = optimize(obj, &cs, &st).unwrap().weights;
        check_basic(&w);
        assert!(gsum(&w, &["C", "D"]) >= d("0.6") - GROUP_TOLERANCE);
    }
}

#[test]
fn group_errors() {
    let ids = ids();
    let unknown = Constraint::GroupBounds {
        group_name: "g".into(),
        members: BTreeSet::from([instrument("ZZZ")]),
        min: d("0"),
        max: d("1"),
    };
    assert!(matches!(
        prepare_constraints(&[unknown], &ids),
        Err(AllocationError::InvalidArgument(_))
    ));
    assert!(matches!(
        prepare_constraints(&[group("g", &["A"], "0.5", "0.2")], &ids),
        Err(AllocationError::InfeasibleConstraints(_))
    ));
    let boxed = |s: &str| Constraint::WeightBounds {
        instrument: instrument(s),
        min: d("0"),
        max: d("0.1"),
    };
    assert!(matches!(
        prepare_constraints(
            &[boxed("A"), boxed("B"), group("g", &["A", "B"], "0.5", "1")],
            &ids
        ),
        Err(AllocationError::InfeasibleConstraints(_))
    ));
    let empty = Constraint::GroupBounds {
        group_name: "g".into(),
        members: BTreeSet::new(),
        min: d("0"),
        max: d("1"),
    };
    assert!(matches!(
        prepare_constraints(&[empty], &ids),
        Err(AllocationError::InvalidArgument(_))
    ));
}

#[test]
fn no_group_path_is_bit_identical() {
    let ids = ids();
    let prepared = prepare_constraints(&[], &ids).unwrap();
    let x = [d("0.7"), d("-0.2"), d("0.9"), d("0.1")];
    let bounds = vec![(Decimal::ZERO, Decimal::ONE); 4];
    assert_eq!(
        project_group_box_simplex(&x, &prepared),
        project_box_simplex(&x, &bounds)
    );
}

#[test]
fn multi_period_steps_satisfy_group() {
    let st = state();
    let cs = [group("fin", &["A", "B"], "0", "0.3")];
    let r = multi_period_optimize(
        AllocationObjective::RiskParity,
        &cs,
        &st,
        &MpoConfig::default(),
    )
    .unwrap();
    for step in &r.steps {
        check_basic(&step.target_weights);
        assert!(gsum(&step.target_weights, &["A", "B"]) <= d("0.3") + GROUP_TOLERANCE);
    }
}

#[test]
fn group_bounds_serde_round_trip() {
    let c = group("fin", &["A", "B"], "0.1", "0.4");
    let json = serde_json::to_string(&c).unwrap();
    assert!(json.contains("\"type\":\"group_bounds\""), "{json}");
    let back: Constraint = serde_json::from_str(&json).unwrap();
    assert_eq!(back, c);
}

#[test]
fn jointly_infeasible_overlapping_groups_are_rejected() {
    // {A,B} ≤ 0.3 and {B,C} ≤ 0.3 over {A,B,C}: Σw = 1 forces
    // (A+B) + (B+C) = 1 + B ≥ 1 > 0.6 — pairwise checks pass, jointly empty.
    let ids: Vec<InstrumentId> = ["A", "B", "C"].iter().map(|s| instrument(s)).collect();
    let cs = vec![
        group("g1", &["A", "B"], "0", "0.3"),
        group("g2", &["B", "C"], "0", "0.3"),
    ];
    assert!(matches!(
        prepare_constraints(&cs, &ids),
        Err(AllocationError::InfeasibleConstraints(_))
    ));
}

#[test]
fn jointly_infeasible_disjoint_groups_are_rejected() {
    // Two disjoint groups capped at 0.3 each over a 4-name universe whose
    // other names are boxed at 0.1 each: at most 0.8 can be invested.
    let cs = vec![
        group("g1", &["A", "B"], "0", "0.3"),
        group("g2", &["C"], "0", "0.3"),
        Constraint::WeightBounds {
            instrument: instrument("D"),
            min: d("0"),
            max: d("0.1"),
        },
    ];
    assert!(matches!(
        prepare_constraints(&cs, &ids()),
        Err(AllocationError::InfeasibleConstraints(_))
    ));
}

#[test]
fn feasible_overlapping_groups_are_honored() {
    // Sector {A,B} ≤ 0.5 overlapping a "large-cap" bucket {B,C} ≤ 0.6.
    let cs = vec![
        group("fin", &["A", "B"], "0", "0.5"),
        group("large", &["B", "C"], "0", "0.6"),
    ];
    let w = optimize(AllocationObjective::RiskParity, &cs, &state())
        .unwrap()
        .weights;
    check_basic(&w);
    assert!(gsum(&w, &["A", "B"]) <= d("0.5") + GROUP_TOLERANCE);
    assert!(gsum(&w, &["B", "C"]) <= d("0.6") + GROUP_TOLERANCE);
}
