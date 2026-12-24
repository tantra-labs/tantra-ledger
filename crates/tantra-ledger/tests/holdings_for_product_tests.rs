//! Core plan 0009 Phase 2: holdings account per order/fill product.

use std::collections::BTreeMap;

use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use tantra_core::Product;
use tantra_ledger::journal::{AccountCode, DoubleEntryLedger, Transaction};

#[test]
fn each_product_maps_to_decided_account() {
    let cases = [
        (Product::Delivery, AccountCode::HOLDINGS_EQUITY_DELIVERY),
        (Product::Mtf, AccountCode::HOLDINGS_EQUITY_DELIVERY),
        (Product::Intraday, AccountCode::HOLDINGS_EQUITY_INTRADAY),
        (Product::CoverOrder, AccountCode::HOLDINGS_EQUITY_INTRADAY),
        (Product::BracketOrder, AccountCode::HOLDINGS_EQUITY_INTRADAY),
        (Product::Normal, AccountCode::HOLDINGS_CARRYFORWARD),
    ];
    for (product, code) in cases {
        let acct = AccountCode::holdings_for_product(product);
        assert_eq!(acct.as_str(), code);
        assert!(acct.kind().is_some());
    }
    assert_eq!(
        AccountCode::HOLDINGS_CARRYFORWARD,
        "Assets:Holdings:Carryforward"
    );
}

#[test]
fn fill_booked_to_carryforward_balances() {
    let ts = Utc.with_ymd_and_hms(2026, 1, 5, 9, 30, 0).unwrap();
    let mut ledger = DoubleEntryLedger::new();
    ledger
        .record_opening_capital("cap", ts, Decimal::from(10_000))
        .unwrap();
    let holdings = AccountCode::holdings_for_product(Product::Normal);
    let amount = Decimal::from(1_000);
    let tx = Transaction::try_new(
        "fill-1",
        ts,
        BTreeMap::from([(holdings.clone(), amount)]),
        BTreeMap::from([(AccountCode::new(AccountCode::CASH_AT_BROKER), amount)]),
        "F&O carry-forward buy",
    )
    .unwrap();
    ledger.post(tx).unwrap();
    assert_eq!(ledger.net_debit_balance(&holdings), amount);
    assert_eq!(ledger.total_holdings_balance(), amount);
    assert!(ledger.verify_double_entry_balance());
    assert!(ledger.verify_accounting_identity().is_ok());
}
