//! Free-allotment corporate action tests (runtime gap 0058).

use chrono::NaiveDate;
use tantra_core::{AccountId, Exchange, InstrumentId, PositionSide, Price, Quantity};
use tantra_ledger::portfolio::CorporateActionExt;
use tantra_ledger::portfolio::{AccountState, CorporateAction};

fn d(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, day).unwrap()
}

fn acme() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "ACME").unwrap()
}

fn allot(account: &str, qty: u64, day: u32) -> CorporateAction {
    CorporateAction::Allotment {
        account: AccountId::new(account),
        instrument: acme(),
        quantity: Quantity::from_u64(qty),
        ex_date: d(day),
    }
}

fn state() -> AccountState {
    AccountState::new(tantra_core::Currency::Inr, Vec::new())
}

#[test]
fn apply_allotment_opens_zero_cost_long_lot() {
    let mut s = state();
    assert!(s.apply_allotment(&allot("a1", 40, 5), d(5)));
    assert_eq!(s.lots.len(), 1);
    let lot = &s.lots[0];
    assert_eq!(lot.side, PositionSide::Long);
    assert_eq!(lot.entry_price, Price::ZERO);
    assert!(lot.cost_basis.amount().is_zero());
    assert_eq!(lot.entry_date, d(5));
    assert_eq!(lot.remaining_quantity, Quantity::from_u64(40));
    assert_eq!(s.positions.len(), 1);
    assert_eq!(s.positions[0].quantity, Quantity::from_u64(40));
}

#[test]
fn apply_allotment_twice_is_a_noop() {
    let mut s = state();
    let a = allot("a1", 40, 5);
    assert!(s.apply_allotment(&a, d(6)));
    assert!(!s.apply_allotment(&a, d(6)));
    assert_eq!(s.lots.len(), 1);
}

#[test]
fn future_ex_date_is_not_applied() {
    let mut s = state();
    assert!(!s.apply_allotment(&allot("a1", 40, 9), d(5)));
    assert!(s.lots.is_empty());
}

#[test]
fn aggregate_application_ignores_allotment() {
    let mut s = state();
    let a = allot("a1", 40, 5);
    s.apply_corporate_actions_to_lots(std::slice::from_ref(&a), d(6));
    assert!(s.lots.is_empty());
    assert!(!s.applied_corporate_actions.contains(&a.action_id()));
}

#[test]
fn action_ids_differ_by_account_and_quantity() {
    let base = allot("a1", 40, 5).action_id();
    assert_ne!(base, allot("a2", 40, 5).action_id());
    assert_ne!(base, allot("a1", 41, 5).action_id());
    assert_eq!(base, allot("a1", 40, 5).action_id());
}

#[test]
fn allotment_serde_round_trip() {
    let a = allot("a1", 40, 5);
    let json = serde_json::to_string(&a).unwrap();
    let back: CorporateAction = serde_json::from_str(&json).unwrap();
    assert_eq!(a, back);
}
