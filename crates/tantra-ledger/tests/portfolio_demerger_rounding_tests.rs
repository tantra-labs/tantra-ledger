//! Demerger fractional-entitlement rounding policy (gap 0021).

use chrono::{NaiveDate, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::str::FromStr;
use tantra_core::{AccountId, Exchange, InstrumentId, Money, PositionSide, Price, Quantity};
use tantra_ledger::portfolio::{
    ActionId, CorporateAction, CorporateActionRounding, TaxLot, adjust_lot_for_demerger,
    adjust_lot_for_demerger_with_policy, reduce_lot_for_demerger,
};

fn lot(qty: u64, price: &str) -> TaxLot {
    TaxLot {
        lot_id: "L1".into(),
        account_id: AccountId::new("acct1"),
        instrument: InstrumentId::try_new(Exchange::Nse, "PARENT").unwrap(),
        side: PositionSide::Long,
        entry_price: Price::from_rupees(price).unwrap(),
        quantity: Quantity::from_u64(qty),
        remaining_quantity: Quantity::from_u64(qty),
        entry_date: NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
        created_at: Utc.with_ymd_and_hms(2026, 1, 2, 9, 15, 0).unwrap(),
        cost_basis: tantra_core::Money::notional(
            Price::from_rupees(price).unwrap(),
            Quantity::from_u64(qty),
            tantra_core::Currency::Inr,
        ),
    }
}

fn child() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "CHILD").unwrap()
}

fn aid() -> ActionId {
    ActionId::from_action(&CorporateAction::Dividend {
        instrument: InstrumentId::try_new(Exchange::Nse, "PARENT").unwrap(),
        amount_per_share: Money::inr(Decimal::ONE),
        ex_date: NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
        record_date: NaiveDate::from_ymd_opt(2026, 3, 2).unwrap(),
        payment_date: NaiveDate::from_ymd_opt(2026, 3, 3).unwrap(),
    })
}

#[test]
fn exact_policy_matches_legacy_and_has_no_cash() {
    let l = lot(7, "100");
    let legacy = adjust_lot_for_demerger(&l, child(), 1, 3, Decimal::new(4, 1), &aid()).unwrap();
    let out = adjust_lot_for_demerger_with_policy(
        &l,
        child(),
        1,
        3,
        Decimal::new(4, 1),
        &aid(),
        CorporateActionRounding::Exact,
    );
    assert_eq!(out.lot.unwrap(), legacy);
    assert!(out.cash_in_lieu.is_none());
}

#[test]
fn floor_golden_7_shares_1_for_3() {
    // 7 * 1/3 = 2.333.. -> 2 whole child shares + 0.333.. cash in lieu.
    let l = lot(7, "100");
    let pct = Decimal::new(4, 1);
    let out = adjust_lot_for_demerger_with_policy(
        &l,
        child(),
        1,
        3,
        pct,
        &aid(),
        CorporateActionRounding::FloorWholeShares,
    );
    let new_lot = out.lot.expect("whole shares retained");
    let cash = out.cash_in_lieu.expect("fraction");
    assert_eq!(new_lot.remaining_quantity.value(), Decimal::from(2));
    assert_eq!(new_lot.quantity.value(), Decimal::from(2));
    assert_eq!(cash.instrument, child());
    let eps = Decimal::from_str("0.000000000000000001").unwrap();
    let total = new_lot.entry_price.value() * Decimal::from(2) + cash.basis.amount();
    assert!((total - Decimal::from(280)).abs() < eps); // 7*100*0.4
}

#[test]
fn floor_below_one_share_drops_lot_entirely_into_cash() {
    let l = lot(1, "100");
    let out = adjust_lot_for_demerger_with_policy(
        &l,
        child(),
        1,
        3,
        Decimal::new(4, 1),
        &aid(),
        CorporateActionRounding::FloorWholeShares,
    );
    assert!(out.lot.is_none());
    let cash = out.cash_in_lieu.unwrap();
    let eps = Decimal::from_str("0.000000000000000001").unwrap();
    assert!((cash.basis.amount() - Decimal::from(40)).abs() < eps);
}

#[test]
fn floor_whole_entitlement_has_no_cash() {
    let l = lot(9, "100");
    let out = adjust_lot_for_demerger_with_policy(
        &l,
        child(),
        1,
        3,
        Decimal::new(4, 1),
        &aid(),
        CorporateActionRounding::FloorWholeShares,
    );
    assert!(out.cash_in_lieu.is_none());
    assert_eq!(
        out.lot.unwrap().remaining_quantity.value(),
        Decimal::from(3)
    );
}

#[test]
fn invalid_ratio_yields_nothing() {
    let out = adjust_lot_for_demerger_with_policy(
        &lot(5, "10"),
        child(),
        0,
        3,
        Decimal::new(4, 1),
        &aid(),
        CorporateActionRounding::FloorWholeShares,
    );
    assert!(out.lot.is_none() && out.cash_in_lieu.is_none());
}

proptest! {
    #[test]
    fn entitlement_and_basis_conserved(
        qty in 1u64..10_000, num in 1u64..9, den in 1u64..9, pct in 1u32..100, px in 1u32..100_000,
    ) {
        let l = lot(qty, &format!("{}.{:02}", px / 100, px % 100));
        let pct = Decimal::new(pct as i64, 2);
        let exact = adjust_lot_for_demerger_with_policy(
            &l, child(), num, den, pct, &aid(), CorporateActionRounding::Exact);
        let floor = adjust_lot_for_demerger_with_policy(
            &l, child(), num, den, pct, &aid(), CorporateActionRounding::FloorWholeShares);
        let exact_lot = exact.lot.unwrap();
        let (l2, c) = (&floor.lot, &floor.cash_in_lieu);
        let fq = c.as_ref().map(|c| c.fractional_quantity.value()).unwrap_or_default();
        let fb = c.as_ref().map(|c| c.basis.amount()).unwrap_or_default();
        let kept_q = l2.as_ref().map(|x| x.remaining_quantity.value()).unwrap_or_default();
        // Basis is the lot's exact `cost_basis` share (gap 0021), not quantity x entry price,
        // which is inexact once the child's basis is rounded to the minor unit.
        let kept_basis = l2
            .as_ref()
            .map(|x| x.remaining_basis().unwrap().amount())
            .unwrap_or_default();
        // Entitlement conserved, retained shares whole, fraction < 1.
        let qeps = Decimal::from_str("0.000000000000000001").unwrap();
        prop_assert!((kept_q + fq - exact_lot.remaining_quantity.value()).abs() < qeps);
        prop_assert_eq!(kept_q, kept_q.floor());
        prop_assert!(fq < Decimal::ONE);
        // Basis conserved within decimal dust.
        let exact_basis = exact_lot.remaining_basis().unwrap().amount();
        prop_assert_eq!(kept_basis + fb, exact_basis);
    }
}

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

#[test]
fn exact_basis_golden_10_shares_1_for_3_pct_0_3333() {
    // Gap 0021: 1000.00 * 0.3333 = 333.30 child; parent keeps 666.70.
    let mut parent = lot(10, "100");
    let child_lot = adjust_lot_for_demerger(&parent, child(), 1, 3, dec("0.3333"), &aid()).unwrap();
    reduce_lot_for_demerger(&mut parent, dec("0.3333"));
    assert_eq!(child_lot.cost_basis, Money::inr(dec("333.30")));
    assert_eq!(parent.cost_basis, Money::inr(dec("666.70")));
}

proptest! {
    #[test]
    fn demerger_child_plus_parent_basis_is_exact(
        qty in 1u64..100_000,
        price in 1u64..1_000_000,
        num in 1u64..20,
        den in 1u64..20,
        pct_bp in 0u32..=10_000,
    ) {
        let pct = Decimal::new(i64::from(pct_bp), 4);
        let mut parent = lot(qty, &price.to_string());
        let original = parent.cost_basis;
        let c = adjust_lot_for_demerger(&parent, child(), num, den, pct, &aid());
        reduce_lot_for_demerger(&mut parent, pct);
        if let Some(c) = c {
            prop_assert_eq!(
                c.cost_basis.checked_add(parent.cost_basis).unwrap(),
                original
            );
        }
    }

    #[test]
    fn demerger_floor_child_plus_cash_basis_is_exact(
        qty in 1u64..100_000,
        price in 1u64..1_000_000,
        num in 1u64..20,
        den in 1u64..20,
        pct_bp in 0u32..=10_000,
    ) {
        let pct = Decimal::new(i64::from(pct_bp), 4);
        let parent = lot(qty, &price.to_string());
        let allocated = adjust_lot_for_demerger(&parent, child(), num, den, pct, &aid())
            .map(|l| l.cost_basis);
        let out = adjust_lot_for_demerger_with_policy(
            &parent, child(), num, den, pct, &aid(),
            CorporateActionRounding::FloorWholeShares,
        );
        if let Some(allocated) = allocated {
            let kept = out.lot.map(|l| l.cost_basis).unwrap_or(Money::inr(Decimal::ZERO));
            let cash = out.cash_in_lieu.map(|c| c.basis).unwrap_or(Money::inr(Decimal::ZERO));
            prop_assert_eq!(kept.checked_add(cash).unwrap(), allocated);
        }
    }
}
