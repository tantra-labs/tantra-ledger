//! Slice C of gap 0018: short booking and account-kind-aware balances.

use chrono::{DateTime, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_ledger::journal::{
    AccountCode, AccountKind, DoubleEntryLedger, LedgerError, ProductType, TaxBreakdown,
};

fn ts() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 5, 9, 30, 0).unwrap()
}

fn funded() -> DoubleEntryLedger {
    let mut ledger = DoubleEntryLedger::new();
    ledger
        .record_opening_capital("cap", ts(), Decimal::from(10_000_000))
        .unwrap();
    ledger
}

fn charges(brokerage: i64) -> TaxBreakdown {
    TaxBreakdown {
        brokerage: Decimal::from(brokerage),
        ..TaxBreakdown::default()
    }
}

fn pnl(ledger: &DoubleEntryLedger) -> Decimal {
    ledger.natural_balance(&AccountCode::new(AccountCode::INCOME_REALIZED_PNL))
}

fn holdings(ledger: &DoubleEntryLedger, p: ProductType) -> Decimal {
    ledger.net_debit_balance(&AccountCode::holdings_for(p))
}

fn assert_sound(ledger: &DoubleEntryLedger) {
    assert!(ledger.verify_accounting_identity().is_ok());
    assert!(ledger.verify_double_entry_balance());
}

#[test]
fn open_short_makes_holdings_negative() {
    let mut l = funded();
    let p = ProductType::Futures;
    l.record_short_open_for(p, "s1", ts(), Decimal::from(1000), &charges(10))
        .unwrap();
    assert_eq!(holdings(&l, p), Decimal::from(-1000));
    assert_eq!(l.total_holdings_balance(), Decimal::from(-1000));
    assert_sound(&l);
}

#[test]
fn cover_lower_is_gain() {
    let mut l = funded();
    let p = ProductType::Futures;
    l.record_short_open_for(p, "s1", ts(), Decimal::from(1000), &charges(10))
        .unwrap();
    l.record_short_cover_for(
        p,
        "c1",
        ts(),
        Decimal::from(900),
        Decimal::from(1000),
        &charges(10),
    )
    .unwrap();
    assert_eq!(holdings(&l, p), Decimal::ZERO);
    assert_eq!(pnl(&l), Decimal::from(100));
    assert_sound(&l);
}

#[test]
fn cover_higher_is_loss() {
    let mut l = funded();
    let p = ProductType::Options;
    l.record_short_open_for(p, "s1", ts(), Decimal::from(1000), &charges(0))
        .unwrap();
    l.record_short_cover_for(
        p,
        "c1",
        ts(),
        Decimal::from(1200),
        Decimal::from(1000),
        &charges(0),
    )
    .unwrap();
    assert_eq!(holdings(&l, p), Decimal::ZERO);
    assert_eq!(pnl(&l), Decimal::from(-200));
    assert_sound(&l);
}

#[test]
fn partial_cover_leaves_residual_short() {
    let mut l = funded();
    let p = ProductType::Delivery;
    l.record_short_open_for(p, "s1", ts(), Decimal::from(1000), &charges(5))
        .unwrap();
    l.record_short_cover_for(
        p,
        "c1",
        ts(),
        Decimal::from(300),
        Decimal::from(400),
        &charges(5),
    )
    .unwrap();
    assert_eq!(holdings(&l, p), Decimal::from(-600));
    assert_eq!(pnl(&l), Decimal::from(100));
    assert_sound(&l);
}

#[test]
fn charges_exceeding_proceeds_post_cash_deficit() {
    let mut l = funded();
    let p = ProductType::Intraday;
    l.record_short_open_for(p, "s1", ts(), Decimal::from(5), &charges(20))
        .unwrap();
    assert_eq!(holdings(&l, p), Decimal::from(-5));
    assert_sound(&l);
}

#[test]
fn non_positive_amounts_rejected() {
    let mut l = funded();
    let p = ProductType::Futures;
    assert!(matches!(
        l.record_short_open_for(p, "s1", ts(), Decimal::ZERO, &charges(0)),
        Err(LedgerError::InvalidAmount)
    ));
    assert!(matches!(
        l.record_short_cover_for(p, "c1", ts(), Decimal::ZERO, Decimal::from(1), &charges(0)),
        Err(LedgerError::InvalidAmount)
    ));
}

#[test]
fn duplicate_tx_id_rejected() {
    let mut l = funded();
    let p = ProductType::Futures;
    l.record_short_open_for(p, "s1", ts(), Decimal::from(100), &charges(1))
        .unwrap();
    assert!(matches!(
        l.record_short_open_for(p, "s1", ts(), Decimal::from(100), &charges(1)),
        Err(LedgerError::DuplicateEntry(_))
    ));
}

#[test]
fn signed_balance_per_kind() {
    let d = Decimal::from(70);
    let c = Decimal::from(30);
    for k in [AccountKind::Asset, AccountKind::Expense] {
        assert_eq!(k.signed_balance(d, c), Decimal::from(40));
    }
    for k in [
        AccountKind::Liability,
        AccountKind::Equity,
        AccountKind::Income,
    ] {
        assert_eq!(k.signed_balance(d, c), Decimal::from(-40));
    }
}

#[test]
fn natural_balance_after_buy_and_sell() {
    let mut l = funded();
    l.record_buy("b1", ts(), Decimal::from(1000), &charges(10))
        .unwrap();
    l.record_sell(
        "s1",
        ts(),
        Decimal::from(1100),
        Decimal::from(1000),
        &charges(10),
    )
    .unwrap();
    let cash = AccountCode::new(AccountCode::CASH_AT_BROKER);
    assert_eq!(
        l.natural_balance(&cash),
        Decimal::from(10_000_000 - 1010 + 1090)
    );
    assert_eq!(
        l.natural_balance(&AccountCode::holdings_for(ProductType::Delivery)),
        Decimal::ZERO
    );
    assert_eq!(
        l.natural_balance(&AccountCode::new(AccountCode::OPENING_CAPITAL)),
        Decimal::from(10_000_000)
    );
    assert_eq!(pnl(&l), Decimal::from(100));
    assert_eq!(
        l.natural_balance(&AccountCode::new(AccountCode::EXPENSES_BROKERAGE)),
        Decimal::from(20)
    );
}

proptest! {
    #[test]
    fn short_sequences_keep_invariants(
        proceeds in 1i64..1_000_000,
        cover in 1i64..1_000_000,
        basis in 1i64..1_000_000,
        fee in 0i64..500,
    ) {
        let mut l = funded();
        let p = ProductType::Futures;
        l.record_short_open_for(p, "o", ts(), Decimal::from(proceeds), &charges(fee)).unwrap();
        prop_assert!(l.verify_accounting_identity().is_ok());
        l.record_short_cover_for(p, "c", ts(), Decimal::from(cover), Decimal::from(basis), &charges(fee)).unwrap();
        prop_assert!(l.verify_accounting_identity().is_ok());
        prop_assert!(l.verify_double_entry_balance());
    }
}
