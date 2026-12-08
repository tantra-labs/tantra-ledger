//! Concentration analytics and impact delta — gap 0023.

use rust_decimal::Decimal;
use std::collections::BTreeMap;
use tantra_core::{Currency, Exchange, OrderSide, Sector};
use tantra_ledger::allocation::{
    AllocationError, BookValuation, ConcentrationLimits, Covariance, InstrumentClassification,
    InstrumentId, Money, Price, ProposedTrade, Quantity, apply_trades,
    compute_concentration_snapshot, compute_impact_delta, euler_risk_shares,
};
use tantra_research::AccumulationKind;

const TOL: Decimal = Decimal::from_parts(1, 0, 0, false, 9);

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn id(s: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, s).unwrap()
}

fn book(pos: &[(&str, u64)], cash: u64) -> BookValuation {
    BookValuation {
        positions: pos
            .iter()
            .map(|(s, v)| (id(s), Money::inr(Decimal::from(*v))))
            .collect(),
        cash: Money::inr(Decimal::from(cash)),
    }
}

fn trade(s: &str, side: OrderSide, qty: u64, price: u64) -> ProposedTrade {
    ProposedTrade {
        instrument: id(s),
        side,
        quantity: Quantity::from_u64(qty),
        price: Price::from_u64(price),
    }
}

fn limits() -> ConcentrationLimits {
    ConcentrationLimits {
        max_single_name: d("0.6"),
        max_sector: d("0.7"),
        max_underlying: None,
    }
}

fn classes(items: &[(&str, &str)]) -> BTreeMap<InstrumentId, InstrumentClassification> {
    items
        .iter()
        .map(|(s, sec)| {
            (
                id(s),
                InstrumentClassification {
                    sector: Some(Sector::try_new(sec).unwrap()),
                    underlying: None,
                },
            )
        })
        .collect()
}

fn diag_cov(items: &[(&str, &str)]) -> Covariance {
    items
        .iter()
        .map(|(s, v)| {
            let row = items
                .iter()
                .map(|(t, _)| (id(t), if s == t { d(v) } else { Decimal::ZERO }))
                .collect();
            (id(s), row)
        })
        .collect()
}

#[test]
fn equal_positions_hhi_and_effective_n() {
    let b = book(&[("A", 500), ("B", 500)], 0);
    let s = compute_concentration_snapshot(&b, &BTreeMap::new(), None).unwrap();
    assert_eq!(s.hhi, d("0.5"));
    assert_eq!(s.effective_n, d("2"));
    assert_eq!(s.max_single_weight, d("0.5"));
    assert_eq!(s.total_equity, Money::inr(d("1000")));
}

#[test]
fn buying_larger_name_concentrates_and_flags() {
    let b = book(&[("A", 600), ("B", 400)], 500);
    // Buy 500 more of A: weights 1100/1500 = 0.7333.
    let t = [trade("A", OrderSide::Buy, 5, 100)];
    let r = compute_impact_delta(&b, &t, &BTreeMap::new(), &limits(), None).unwrap();
    assert!(r.delta.hhi_after() > r.delta.hhi_before());
    assert!(r.delta.is_concentrating());
    let flags = r.delta.single_point_accumulation_flags();
    assert_eq!(flags.len(), 1);
    assert_eq!(flags[0].kind, AccumulationKind::SingleName);
}

#[test]
fn buying_new_name_dilutes_without_flags() {
    let b = book(&[("A", 500), ("B", 500)], 500);
    let t = [trade("C", OrderSide::Buy, 5, 100)];
    let r = compute_impact_delta(&b, &t, &BTreeMap::new(), &limits(), None).unwrap();
    assert!(r.delta.hhi_after() < r.delta.hhi_before());
    assert!(!r.delta.is_concentrating());
    assert!(r.delta.single_point_accumulation_flags().is_empty());
}

#[test]
fn sector_weights_aggregate_and_flag() {
    let cl = classes(&[("A", "Banks"), ("B", "Banks"), ("C", "IT")]);
    let b = book(&[("A", 300), ("B", 300), ("C", 400)], 400);
    let s = compute_concentration_snapshot(&b, &cl, None).unwrap();
    let banks = s
        .sector_weights
        .iter()
        .find(|w| w.sector.as_str() == "Banks")
        .unwrap();
    assert_eq!(banks.weight, d("0.6"));
    // Buy 300 of A: banks = 900/1300 = 0.69 -> below 0.7; buy 400: 1000/1400 = 0.714.
    let t = [trade("A", OrderSide::Buy, 4, 100)];
    let r = compute_impact_delta(&b, &t, &cl, &limits(), None).unwrap();
    let flags = r.delta.single_point_accumulation_flags();
    assert!(
        flags
            .iter()
            .any(|f| f.kind == AccumulationKind::Sector && f.subject == "Banks")
    );
}

#[test]
fn no_flag_when_trade_reduces_overweight_sector() {
    let cl = classes(&[("A", "Banks"), ("B", "Banks"), ("C", "IT")]);
    let b = book(&[("A", 500), ("B", 400), ("C", 100)], 0);
    // Banks 0.9 over cap; selling A reduces to 0.8333 (still over).
    let t = [trade("A", OrderSide::Sell, 1, 100)];
    let r = compute_impact_delta(&b, &t, &cl, &limits(), None).unwrap();
    assert!(
        !r.delta
            .single_point_accumulation_flags()
            .iter()
            .any(|f| f.kind == AccumulationKind::Sector)
    );
}

#[test]
fn euler_shares_diagonal() {
    let cov = diag_cov(&[("A", "0.04"), ("B", "0.09")]);
    let w: BTreeMap<_, _> = [(id("A"), d("0.5")), (id("B"), d("0.5"))].into();
    let shares = euler_risk_shares(&w, &cov).unwrap();
    let denom = d("0.25") * d("0.04") + d("0.25") * d("0.09");
    assert!((shares[&id("A")] - d("0.25") * d("0.04") / denom).abs() <= TOL);
    assert!((shares[&id("B")] - d("0.25") * d("0.09") / denom).abs() <= TOL);
    let total: Decimal = shares.values().copied().sum();
    assert!((total - Decimal::ONE).abs() <= TOL);
}

#[test]
fn marginal_correlation_perfectly_correlated_is_one() {
    // sigma_A = 0.2, sigma_C = 0.3, cov = 0.06.
    let mut cov = diag_cov(&[("A", "0.04"), ("C", "0.09")]);
    cov.get_mut(&id("A")).unwrap().insert(id("C"), d("0.06"));
    cov.get_mut(&id("C")).unwrap().insert(id("A"), d("0.06"));
    let b = book(&[("A", 1000)], 1000);
    let t = [trade("C", OrderSide::Buy, 5, 100)];
    let r = compute_impact_delta(&b, &t, &BTreeMap::new(), &limits(), Some(&cov)).unwrap();
    let mc = r.delta.marginal_correlations();
    assert_eq!(mc.len(), 1);
    assert!((mc[0].correlation - Decimal::ONE).abs() <= TOL);
}

#[test]
fn errors() {
    let l = limits();
    let none = BTreeMap::new();
    let b = book(&[("A", 500)], 100);
    assert!(matches!(
        compute_impact_delta(&b, &[trade("A", OrderSide::Buy, 5, 100)], &none, &l, None),
        Err(AllocationError::InvalidArgument(m)) if m.contains("insufficient cash")
    ));
    assert!(matches!(
        compute_impact_delta(&b, &[trade("A", OrderSide::Sell, 6, 100)], &none, &l, None),
        Err(AllocationError::InvalidArgument(m)) if m.contains("sell exceeds")
    ));
    let mut mixed = book(&[("A", 500)], 100);
    mixed
        .positions
        .insert(id("B"), Money::new(d("10"), Currency::Usd));
    assert!(matches!(
        compute_concentration_snapshot(&mixed, &none, None),
        Err(AllocationError::InvalidArgument(m)) if m.contains("mixed currencies")
    ));
    let cov = diag_cov(&[("A", "0.04")]);
    assert!(matches!(
        compute_impact_delta(
            &b,
            &[trade("C", OrderSide::Buy, 1, 100)],
            &none,
            &l,
            Some(&cov)
        ),
        Err(AllocationError::InvalidArgument(_))
    ));
}

#[test]
fn overflowing_trade_notional_is_an_error_not_a_panic() {
    let book = BookValuation {
        positions: BTreeMap::new(),
        cash: Money::inr(d("1000")),
    };
    let huge = ProposedTrade {
        instrument: id("A"),
        side: OrderSide::Buy,
        quantity: Quantity::try_new(d("100000000000000000000")).unwrap(),
        price: Price::try_new(d("100000000000000000000")).unwrap(),
    };
    assert!(matches!(
        apply_trades(&book, &[huge]),
        Err(AllocationError::InvalidArgument(_))
    ));
}
