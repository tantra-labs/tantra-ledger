//! `TaxLot::cost_basis` stays consistent through corporate actions (core plan 0008 W2).

use chrono::{NaiveDate, TimeZone, Utc};
use rust_decimal::Decimal;
use tantra_core::{
    AccountId, Currency, Exchange, InstrumentId, Money, PositionSide, Price, Quantity,
};
use tantra_ledger::portfolio::CorporateActionExt;
use tantra_ledger::portfolio::{
    AccountState, CorporateAction, TaxLot, adjust_lot_for_demerger, adjust_lot_for_split,
    reduce_lot_for_demerger,
};

fn inst(sym: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, sym).unwrap()
}

fn lot(qty: u64, price: &str) -> TaxLot {
    let entry_price = Price::from_rupees(price).unwrap();
    let quantity = Quantity::from_u64(qty);
    TaxLot {
        lot_id: "L1".into(),
        account_id: AccountId::new("acct1"),
        instrument: inst("RELIANCE"),
        side: PositionSide::Long,
        entry_price,
        quantity,
        remaining_quantity: quantity,
        entry_date: NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
        created_at: Utc.with_ymd_and_hms(2026, 1, 2, 9, 15, 0).unwrap(),
        cost_basis: Money::notional(entry_price, quantity, Currency::Inr),
    }
}

#[test]
fn recorded_lot_carries_price_times_quantity_basis() {
    let mut state = AccountState::new(Currency::Inr, vec![]);
    let l = lot(10, "250");
    state.record_lot(&l);
    assert_eq!(
        state.lots[0].cost_basis,
        Money::new(Decimal::from(2500), Currency::Inr)
    );
}

#[test]
fn split_leaves_cost_basis_unchanged() {
    let mut l = lot(10, "1000");
    let before = l.cost_basis;
    adjust_lot_for_split(&mut l, 2, 1);
    assert_eq!(l.cost_basis, before);
    assert_eq!(
        Money::notional(l.entry_price, l.quantity, Currency::Inr),
        before
    );
}

#[test]
fn demerger_parent_plus_child_basis_equals_original() {
    let mut parent = lot(100, "1000");
    let original = parent.cost_basis;
    let action = CorporateAction::Demerger {
        instrument: inst("RELIANCE"),
        new_instrument: inst("ACME"),
        allocation_numerator: 1,
        allocation_denominator: 1,
        cost_basis_allocation_pct: Decimal::new(40, 2),
        ex_date: NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
    };
    let child = adjust_lot_for_demerger(
        &parent,
        inst("ACME"),
        1,
        1,
        Decimal::new(40, 2),
        &action.action_id(),
    )
    .unwrap();
    reduce_lot_for_demerger(&mut parent, Decimal::new(40, 2));
    assert_eq!(
        parent.cost_basis.checked_add(child.cost_basis).unwrap(),
        original
    );
}
