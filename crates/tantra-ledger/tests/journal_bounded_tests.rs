//! Bounded journal transaction log (gap 0022 item 4).

use chrono::{TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use tantra_ledger::journal::{AccountCode, DoubleEntryLedger, LedgerError, Transaction};

fn tx(id: &str) -> Transaction {
    let amt = Decimal::from(100);
    let mut d = BTreeMap::new();
    d.insert(AccountCode::new(AccountCode::CASH_AT_BROKER), amt);
    let mut c = BTreeMap::new();
    c.insert(AccountCode::new(AccountCode::OPENING_CAPITAL), amt);
    Transaction::try_new(
        id,
        Utc.with_ymd_and_hms(2026, 4, 1, 9, 15, 0).unwrap(),
        d,
        c,
        "dep",
    )
    .unwrap()
}

#[test]
fn default_ledger_is_unbounded() {
    let mut l = DoubleEntryLedger::new();
    assert_eq!(l.max_transactions(), None);
    for i in 0..200 {
        l.post(tx(&format!("t{i}"))).unwrap();
    }
    assert_eq!(l.transactions().len(), 200);
}

#[test]
fn cap_fails_closed_and_is_atomic() {
    let mut l = DoubleEntryLedger::with_max_transactions(2);
    l.post(tx("a")).unwrap();
    l.post(tx("b")).unwrap();
    let before = l.total_debits();
    let err = l.post(tx("c")).unwrap_err();
    assert!(matches!(err, LedgerError::CapacityExceeded { limit: 2 }));
    assert_eq!(l.transactions().len(), 2);
    assert_eq!(l.total_debits(), before);
    // Duplicate id still reports duplicate, not capacity.
    assert!(matches!(
        l.post(tx("a")),
        Err(LedgerError::DuplicateEntry(_))
    ));
}

proptest! {
    #[test]
    fn transactions_never_exceed_cap(cap in 1usize..10, n in 0usize..40) {
        let mut l = DoubleEntryLedger::with_max_transactions(cap);
        let mut ok = 0;
        for i in 0..n {
            if l.post(tx(&format!("t{i}"))).is_ok() { ok += 1; }
            prop_assert!(l.transactions().len() <= cap);
        }
        prop_assert_eq!(ok, n.min(cap));
    }
}
