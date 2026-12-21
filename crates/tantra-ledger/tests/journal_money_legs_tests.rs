//! Gap 0018(b)/(d) provider side: `Money`-legged constructor and the
//! `JournalTransaction` conversions.

use chrono::{TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_core::{Currency, Money};
use tantra_ledger::journal::{AccountCode, DoubleEntryLedger, LedgerError, Transaction};
use tantra_ledger::repository::JournalTransaction;

fn ts() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn cash() -> AccountCode {
    AccountCode::try_new("Assets:Cash").unwrap()
}
fn equity() -> AccountCode {
    AccountCode::try_new("Equity:Capital").unwrap()
}

fn inr(n: i64) -> Money {
    Money::inr(Decimal::from(n))
}

#[test]
fn money_legs_build_a_valid_transaction() {
    let tx = Transaction::try_from_money_legs(
        "t1",
        ts(),
        [(cash(), inr(100))],
        [(equity(), inr(100))],
        "fund",
    )
    .unwrap();
    assert_eq!(tx.debits()[&cash()], Decimal::from(100));
    DoubleEntryLedger::new().post(tx).unwrap();
}

#[test]
fn money_legs_reject_unbalanced_empty_nonpositive_and_foreign_currency() {
    let bad = |d: Vec<(AccountCode, Money)>, c: Vec<(AccountCode, Money)>| {
        Transaction::try_from_money_legs("t", ts(), d, c, "x")
    };
    assert!(bad(vec![(cash(), inr(100))], vec![(equity(), inr(99))]).is_err());
    assert!(bad(vec![], vec![]).is_err());
    assert!(bad(vec![(cash(), inr(0))], vec![(equity(), inr(0))]).is_err());
    let usd = Money::new(Decimal::from(100), Currency::Usd);
    assert!(matches!(
        bad(vec![(cash(), usd)], vec![(equity(), usd)]),
        Err(LedgerError::InvalidAmount)
    ));
}

#[test]
fn repeated_account_legs_are_summed() {
    let tx = Transaction::try_from_money_legs(
        "t",
        ts(),
        [(cash(), inr(60)), (cash(), inr(40))],
        [(equity(), inr(100))],
        "x",
    )
    .unwrap();
    assert_eq!(tx.debits()[&cash()], Decimal::from(100));
}

#[test]
fn round_trips_with_repository_journal_transaction() {
    let tx = Transaction::try_from_money_legs(
        "t9",
        ts(),
        [(cash(), inr(25))],
        [(equity(), inr(25))],
        "d",
    )
    .unwrap();
    let jt = JournalTransaction::try_from(&tx).unwrap();
    assert_eq!(jt.id.as_str(), "t9");
    assert_eq!(jt.debits[0].amount, inr(25));
    let back = Transaction::try_from(&jt).unwrap();
    assert_eq!(back, tx);
}

#[test]
fn unbalanced_journal_transaction_is_rejected_on_conversion() {
    let mut jt = JournalTransaction::try_from(
        &Transaction::try_from_money_legs("t", ts(), [(cash(), inr(5))], [(equity(), inr(5))], "")
            .unwrap(),
    )
    .unwrap();
    jt.credits[0].amount = inr(4);
    assert!(Transaction::try_from(&jt).is_err());
}

proptest! {
    #[test]
    fn any_accepted_money_tx_converts_and_balances(
        a in 1i64..1_000_000, b in 1i64..1_000_000,
    ) {
        let r = Transaction::try_from_money_legs(
            "p", ts(), [(cash(), inr(a)), (equity(), inr(b))], [(equity(), inr(a + b))], "",
        );
        let tx = r.unwrap();
        let d: Decimal = tx.debits().values().copied().sum();
        let c: Decimal = tx.credits().values().copied().sum();
        prop_assert_eq!(d, c);
        let jt = JournalTransaction::try_from(&tx).unwrap();
        prop_assert_eq!(Transaction::try_from(&jt).unwrap(), tx);
    }
}
