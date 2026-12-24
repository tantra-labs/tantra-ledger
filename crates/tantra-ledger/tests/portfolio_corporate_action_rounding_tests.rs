//! Fractional-share rounding policy for split/bonus (gap 0021).

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::str::FromStr;
use tantra_core::{AccountId, Exchange, InstrumentId, PositionSide, Price, Quantity};
use tantra_ledger::portfolio::{
    CorporateActionRounding, TaxLot, adjust_lot_for_bonus, adjust_lot_for_bonus_with_policy,
    adjust_lot_for_split, adjust_lot_for_split_with_policy,
};

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 9, 15, 0).unwrap()
}

fn lot(qty: u64, price: &str) -> TaxLot {
    TaxLot {
        lot_id: "L1".into(),
        account_id: AccountId::new("acct1"),
        instrument: InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        side: PositionSide::Long,
        entry_price: Price::from_rupees(price).unwrap(),
        quantity: Quantity::from_u64(qty),
        remaining_quantity: Quantity::from_u64(qty),
        entry_date: NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
        created_at: fixed_now(),
        cost_basis: tantra_core::Money::notional(
            Price::from_rupees(price).unwrap(),
            Quantity::from_u64(qty),
            tantra_core::Currency::Inr,
        ),
    }
}

fn eps() -> Decimal {
    Decimal::from_str("0.000000000000000001").unwrap()
}

#[test]
fn golden_bonus_1_3_exact_keeps_fraction() {
    let mut l = lot(10, "100");
    let cash = adjust_lot_for_bonus_with_policy(&mut l, 1, 3, CorporateActionRounding::Exact);
    assert!(cash.is_none());
    let q = l.remaining_quantity.value();
    assert!((q - Decimal::from_str("13.333333333333333333333333333").unwrap()).abs() < eps());
}

#[test]
fn golden_bonus_1_3_floor_emits_cash_in_lieu() {
    let mut l = lot(10, "100");
    let cash =
        adjust_lot_for_bonus_with_policy(&mut l, 1, 3, CorporateActionRounding::FloorWholeShares)
            .expect("fraction expected");
    assert_eq!(l.remaining_quantity.value(), Decimal::from(13));
    assert_eq!(l.quantity.value(), Decimal::from(13));
    assert!(
        (cash.fractional_quantity.value()
            - Decimal::from_str("0.333333333333333333333333333").unwrap())
        .abs()
            < eps()
    );
    let retained = l.entry_price.value() * l.remaining_quantity.value();
    let total = retained + cash.basis.amount();
    assert!((total - Decimal::from(1000)).abs() < eps());
}

#[test]
fn golden_split_3_2_odd_lot() {
    let mut l = lot(5, "100");
    let cash =
        adjust_lot_for_split_with_policy(&mut l, 3, 2, CorporateActionRounding::FloorWholeShares)
            .expect("fraction expected");
    assert_eq!(l.remaining_quantity.value(), Decimal::from(7));
    assert_eq!(
        cash.fractional_quantity.value(),
        Decimal::from_str("0.5").unwrap()
    );
    let total = l.entry_price.value() * l.remaining_quantity.value() + cash.basis.amount();
    assert_eq!(total, Decimal::from(500));
}

#[test]
fn exact_policy_equals_legacy_functions() {
    let mut a = lot(7, "123.45");
    let mut b = a.clone();
    adjust_lot_for_split(&mut a, 3, 2);
    assert!(
        adjust_lot_for_split_with_policy(&mut b, 3, 2, CorporateActionRounding::Exact).is_none()
    );
    assert_eq!(a, b);
    adjust_lot_for_bonus(&mut a, 1, 3);
    assert!(
        adjust_lot_for_bonus_with_policy(&mut b, 1, 3, CorporateActionRounding::default())
            .is_none()
    );
    assert_eq!(a, b);
}

proptest! {
    #[test]
    fn total_basis_invariant_under_split_and_bonus(
        qty in 1u64..100_000,
        price in 1u64..1_000_000,
        num in 1u64..20,
        den in 1u64..20,
        bonus in any::<bool>(),
    ) {
        let mut l = lot(qty, &price.to_string());
        let original = l.entry_price.value() * l.remaining_quantity.value();
        let cash = if bonus {
            adjust_lot_for_bonus_with_policy(&mut l, num, den, CorporateActionRounding::FloorWholeShares)
        } else {
            adjust_lot_for_split_with_policy(&mut l, num, den, CorporateActionRounding::FloorWholeShares)
        };
        let rem = l.remaining_quantity.value();
        prop_assert_eq!(rem, rem.floor());
        let basis = cash.map(|c| c.basis.amount()).unwrap_or(Decimal::ZERO);
        let total = l.entry_price.value() * rem + basis;
        let rel = (total - original).abs() / original;
        prop_assert!(rel < eps(), "rel err {rel}");
    }
}
