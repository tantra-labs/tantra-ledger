//! Bounded journal store (gap 0022 item 4).

use chrono::NaiveDate;
use proptest::prelude::*;
use tantra_core::Currency;

#[path = "performance_common/mod.rs"]
mod common;
use common::win_trade;
use tantra_ledger::performance::model::{AccountProvenance, JournalAccountId};
use tantra_ledger::performance::store::{JournalStore, StoreError, StoreLimits};

fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, d).unwrap()
}

fn acct(s: &str) -> JournalAccountId {
    JournalAccountId::new(s.to_string())
}

#[test]
fn default_store_is_unbounded() {
    assert_eq!(StoreLimits::default(), StoreLimits::unbounded());
    let mut s = JournalStore::new();
    for i in 0..50 {
        s.create_account(
            acct(&format!("a{i}")),
            "x",
            AccountProvenance::Manual,
            Currency::Inr,
        )
        .unwrap();
    }
    assert_eq!(s.account_count(), 50);
}

#[test]
fn accounts_cap_fails_closed() {
    let mut s = JournalStore::with_limits(StoreLimits {
        max_accounts: Some(2),
        ..StoreLimits::unbounded()
    });
    for i in 0..2 {
        s.create_account(
            acct(&format!("a{i}")),
            "x",
            AccountProvenance::Manual,
            Currency::Inr,
        )
        .unwrap();
    }
    let err = s
        .create_account(acct("a9"), "x", AccountProvenance::Manual, Currency::Inr)
        .unwrap_err();
    assert_eq!(
        err,
        StoreError::CapacityExceeded {
            collection: "accounts",
            limit: 2
        }
    );
    assert_eq!(s.account_count(), 2);
}

#[test]
fn notes_cap_allows_overwrite_but_not_growth() {
    let mut s = JournalStore::with_limits(StoreLimits {
        max_notes: Some(1),
        ..StoreLimits::unbounded()
    });
    let a = acct("a");
    s.create_account(a.clone(), "x", AccountProvenance::Manual, Currency::Inr)
        .unwrap();
    s.set_note(&a, day(1), "one").unwrap();
    s.set_note(&a, day(1), "again").unwrap();
    assert!(matches!(
        s.set_note(&a, day(2), "two"),
        Err(StoreError::CapacityExceeded {
            collection: "notes",
            limit: 1
        })
    ));
    assert_eq!(s.note_count(), 1);
}

#[test]
fn annotation_cap_fails_closed() {
    let mut s = JournalStore::with_limits(StoreLimits {
        max_annotations: Some(1),
        ..StoreLimits::unbounded()
    });
    let ann = common::annotation();
    s.set_annotation("t1", ann.clone()).unwrap();
    s.set_annotation("t1", ann.clone()).unwrap();
    assert!(matches!(
        s.set_annotation("t2", ann),
        Err(StoreError::CapacityExceeded {
            collection: "annotations",
            ..
        })
    ));
}

#[test]
fn closed_trades_cap_and_archive() {
    let mut s = JournalStore::with_limits(StoreLimits {
        max_closed_trades: Some(2),
        ..StoreLimits::unbounded()
    });
    s.try_set_closed_trade(win_trade("t1", day(1))).unwrap();
    s.try_set_closed_trade(win_trade("t2", day(2))).unwrap();
    s.try_set_closed_trade(win_trade("t2", day(2))).unwrap(); // replace ok
    assert!(matches!(
        s.try_set_closed_trade(win_trade("t3", day(3))),
        Err(StoreError::CapacityExceeded {
            collection: "closed_trades",
            limit: 2
        })
    ));
    // Legacy infallible setter cannot fail: it rejects and counts.
    s.set_closed_trade(win_trade("t4", day(4)));
    assert_eq!(s.closed_trade_count(), 2);
    assert_eq!(s.rejected_closed_trades(), 1);

    let archived = s.archive_closed_trades_before(day(2));
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].trade_id, "t1");
    s.try_set_closed_trade(win_trade("t3", day(3))).unwrap();
    assert_eq!(s.closed_trade_count(), 2);
}

#[test]
fn notes_archive_returns_evicted() {
    let mut s = JournalStore::new();
    let a = acct("a");
    s.create_account(a.clone(), "x", AccountProvenance::Manual, Currency::Inr)
        .unwrap();
    s.set_note(&a, day(1), "old").unwrap();
    s.set_note(&a, day(5), "new").unwrap();
    let out = s.archive_notes_before(day(3));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].day, day(1));
    assert_eq!(s.note_count(), 1);
}

proptest! {
    #[test]
    fn closed_trades_never_exceed_cap(cap in 1usize..8, ids in proptest::collection::vec(0u32..20, 0..60)) {
        let mut s = JournalStore::with_limits(StoreLimits {
            max_closed_trades: Some(cap),
            ..StoreLimits::unbounded()
        });
        for id in ids {
            let _ = s.try_set_closed_trade(win_trade(&format!("t{id}"), day(1)));
            prop_assert!(s.closed_trade_count() <= cap);
        }
    }
}
