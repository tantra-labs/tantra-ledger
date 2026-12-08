//! Signed (short / margin) concentration books — gap 0025.

use proptest::prelude::*;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use tantra_core::{Exchange, OrderSide};
use tantra_ledger::allocation::{
    AllocationError, BookValuation, ConcentrationLimits, InstrumentId, Money, Price, ProposedTrade,
    Quantity, apply_trades, apply_trades_signed, compute_concentration_snapshot,
    compute_signed_concentration_snapshot, compute_signed_impact_delta,
};

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn id(s: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, s).unwrap()
}

fn signed_book(pos: &[(&str, i64)], cash: i64) -> BookValuation {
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

fn pos(b: &BookValuation, s: &str) -> Option<Decimal> {
    b.positions.get(&id(s)).map(|m| m.amount())
}

fn equity(b: &BookValuation) -> Decimal {
    b.positions.values().map(|m| m.amount()).sum::<Decimal>() + b.cash.amount()
}

#[test]
fn golden_long_short_book() {
    let b = signed_book(&[("A", 600), ("B", -400)], 100);
    let s = compute_signed_concentration_snapshot(&b, &BTreeMap::new(), None).unwrap();
    assert_eq!(s.weights[&id("A")], d("0.6"));
    assert_eq!(s.weights[&id("B")], d("0.4"));
    assert_eq!(s.invested, Money::inr(d("1000")));
    assert_eq!(s.total_equity, Money::inr(d("300")));
    assert_eq!(s.hhi, d("0.52"));
}

#[test]
fn long_only_api_still_rejects_shorts() {
    let b = signed_book(&[("A", -400)], 100);
    assert!(matches!(
        compute_concentration_snapshot(&b, &BTreeMap::new(), None),
        Err(AllocationError::InvalidArgument(m)) if m.contains("negative position")
    ));
}

#[test]
fn buy_against_short_reduces_gross_and_can_flip() {
    let b = signed_book(&[("B", -400)], 1000);
    let r = apply_trades_signed(&b, &[trade("B", OrderSide::Buy, 1, 150)], false).unwrap();
    assert_eq!(pos(&r, "B"), Some(d("-250")));
    assert_eq!(r.cash.amount(), d("850"));
    let r = apply_trades_signed(&b, &[trade("B", OrderSide::Buy, 5, 100)], false).unwrap();
    assert_eq!(pos(&r, "B"), Some(d("100")));
    let r = apply_trades_signed(&b, &[trade("B", OrderSide::Buy, 4, 100)], false).unwrap();
    assert_eq!(pos(&r, "B"), None);
    assert_eq!(equity(&r), equity(&b));
}

#[test]
fn sell_opens_and_extends_short() {
    let b = signed_book(&[], 1000);
    let r = apply_trades_signed(&b, &[trade("S", OrderSide::Sell, 3, 100)], false).unwrap();
    assert_eq!(pos(&r, "S"), Some(d("-300")));
    assert_eq!(r.cash.amount(), d("1300"));
    let r = apply_trades_signed(&r, &[trade("S", OrderSide::Sell, 1, 100)], false).unwrap();
    assert_eq!(pos(&r, "S"), Some(d("-400")));
    assert_eq!(equity(&r), d("1000"));
}

#[test]
fn negative_cash_needs_margin() {
    let b = signed_book(&[], 100);
    let t = [trade("A", OrderSide::Buy, 5, 100)];
    assert!(matches!(
        apply_trades_signed(&b, &t, false),
        Err(AllocationError::InvalidArgument(m)) if m.contains("insufficient cash")
    ));
    let r = apply_trades_signed(&b, &t, true).unwrap();
    assert_eq!(r.cash.amount(), d("-400"));
    assert_eq!(pos(&r, "A"), Some(d("500")));
    assert_eq!(equity(&r), d("100"));
    // Negative starting cash is rejected without margin.
    let neg = signed_book(&[], -1);
    assert!(apply_trades_signed(&neg, &[], false).is_err());
    assert!(apply_trades_signed(&neg, &[], true).is_ok());
}

#[test]
fn signed_impact_delta_on_short_book() {
    let b = signed_book(&[("A", 600), ("B", -400)], 100);
    let limits = ConcentrationLimits {
        max_single_name: d("0.6"),
        max_sector: d("0.9"),
        max_underlying: None,
    };
    // Sell 600 more of B: gross 1600, B weight 1000/1600 = 0.625 > 0.6.
    let r = compute_signed_impact_delta(
        &b,
        &[trade("B", OrderSide::Sell, 6, 100)],
        &BTreeMap::new(),
        &limits,
        None,
        false,
    )
    .unwrap();
    assert_eq!(r.after.invested, Money::inr(d("1600")));
    assert_eq!(r.after.total_equity, r.before.total_equity);
    assert_eq!(r.delta.single_point_accumulation_flags().len(), 1);
}

proptest! {
    #[test]
    fn long_only_signed_snapshot_equals_existing(
        vals in prop::collection::vec(0u32..100_000, 0..6),
        cash in 0u32..100_000,
    ) {
        let positions: BTreeMap<_, _> = vals
            .iter()
            .enumerate()
            .map(|(i, v)| (id(&format!("S{i}")), Money::inr(Decimal::from(*v))))
            .collect();
        let b = BookValuation { positions, cash: Money::inr(Decimal::from(cash)) };
        let none = BTreeMap::new();
        prop_assert_eq!(
            compute_signed_concentration_snapshot(&b, &none, None).unwrap(),
            compute_concentration_snapshot(&b, &none, None).unwrap()
        );
    }

    #[test]
    fn long_only_signed_apply_equals_existing(
        vals in prop::collection::vec(1u32..100_000, 1..5),
        qty in 1u64..20,
        price in 1u64..50,
        sell in any::<bool>(),
    ) {
        let positions: BTreeMap<_, _> = vals
            .iter()
            .enumerate()
            .map(|(i, v)| (id(&format!("S{i}")), Money::inr(Decimal::from(*v))))
            .collect();
        let b = BookValuation { positions, cash: Money::inr(Decimal::from(1_000_000u32)) };
        let side = if sell { OrderSide::Sell } else { OrderSide::Buy };
        let t = [trade("S0", side, qty, price)];
        if let Ok(expected) = apply_trades(&b, &t) {
            prop_assert_eq!(apply_trades_signed(&b, &t, false).unwrap(), expected);
        }
    }

    #[test]
    fn gross_weights_sum_to_one_and_equity_is_conserved(
        vals in prop::collection::vec(-100_000i64..100_000, 1..6),
        cash in -1000i64..100_000,
        qty in 1u64..20,
        price in 1u64..50,
        sell in any::<bool>(),
    ) {
        let positions: Vec<(String, i64)> = vals
            .iter()
            .enumerate()
            .map(|(i, v)| (format!("S{i}"), *v))
            .collect();
        let refs: Vec<(&str, i64)> = positions.iter().map(|(s, v)| (s.as_str(), *v)).collect();
        let b = signed_book(&refs, cash);
        let s = compute_signed_concentration_snapshot(&b, &BTreeMap::new(), None).unwrap();
        if s.weights.is_empty() {
            prop_assert_eq!(s.invested.amount(), Decimal::ZERO);
        } else {
            let total: Decimal = s.weights.values().copied().sum();
            prop_assert!((total - Decimal::ONE).abs() <= d("0.000000001"));
        }
        let side = if sell { OrderSide::Sell } else { OrderSide::Buy };
        let after = apply_trades_signed(&b, &[trade("S0", side, qty, price)], true).unwrap();
        prop_assert_eq!(equity(&after), equity(&b));
    }
}
