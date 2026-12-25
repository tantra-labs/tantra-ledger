//! Gap 0018(b)/(d): a `Transaction` records its currency; `Money`-legged
//! construction; the ledger refuses foreign-currency postings.

use chrono::{TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_core::{Currency, Money};
use tantra_ledger::journal::{AccountCode, DoubleEntryLedger, LedgerError, Transaction};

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

fn usd(n: i64) -> Money {
    Money::new(Decimal::from(n), Currency::Usd)
}

fn usd_tx(id: &str) -> Transaction {
    Transaction::try_from_money_legs(id, ts(), [(cash(), usd(100))], [(equity(), usd(100))], "u")
        .unwrap()
}

#[test]
fn money_legs_build_a_valid_inr_transaction() {
    let tx = Transaction::try_from_money_legs(
        "t1",
        ts(),
        [(cash(), inr(100))],
        [(equity(), inr(100))],
        "fund",
    )
    .unwrap();
    assert_eq!(tx.currency(), Currency::Inr);
    assert_eq!(tx.debits()[&cash()], Decimal::from(100));
    DoubleEntryLedger::new().post(tx).unwrap();
}

#[test]
fn usd_legs_build_a_usd_transaction() {
    let tx = usd_tx("u1");
    assert_eq!(tx.currency(), Currency::Usd);
    let legs: Vec<_> = tx.debit_legs().collect();
    assert_eq!(legs, vec![(&cash(), usd(100))]);
    let legs: Vec<_> = tx.credit_legs().collect();
    assert_eq!(legs, vec![(&equity(), usd(100))]);
}

#[test]
fn money_legs_reject_unbalanced_empty_nonpositive_and_mixed_currency() {
    let bad = |d: Vec<(AccountCode, Money)>, c: Vec<(AccountCode, Money)>| {
        Transaction::try_from_money_legs("t", ts(), d, c, "x")
    };
    assert!(bad(vec![(cash(), inr(100))], vec![(equity(), inr(99))]).is_err());
    assert!(bad(vec![], vec![]).is_err());
    assert!(bad(vec![(cash(), inr(0))], vec![(equity(), inr(0))]).is_err());
    assert!(matches!(
        bad(vec![(cash(), usd(100))], vec![(equity(), inr(100))]),
        Err(LedgerError::InvalidAmount)
    ));
    assert!(matches!(
        bad(
            vec![(cash(), usd(50)), (cash(), inr(50))],
            vec![(equity(), usd(100))]
        ),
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
fn serde_round_trip_keeps_currency() {
    let tx = usd_tx("u2");
    let json = serde_json::to_string(&tx).unwrap();
    assert!(json.contains("\"currency\":\"Usd\""), "{json}");
    let back: Transaction = serde_json::from_str(&json).unwrap();
    assert_eq!(back, tx);
}

#[test]
fn json_without_currency_reads_as_inr() {
    let tx = Transaction::try_from_money_legs(
        "old",
        ts(),
        [(cash(), inr(7))],
        [(equity(), inr(7))],
        "legacy",
    )
    .unwrap();
    let mut value = serde_json::to_value(&tx).unwrap();
    value.as_object_mut().unwrap().remove("currency").unwrap();
    let back: Transaction = serde_json::from_value(value).unwrap();
    assert_eq!(back.currency(), Currency::Inr);
    assert_eq!(back, tx);
}

#[test]
fn inr_ledger_refuses_usd_transaction_and_state_is_unchanged() {
    let mut ledger = DoubleEntryLedger::new();
    assert_eq!(ledger.currency(), Currency::Inr);
    let before_debits = ledger.debit_balances().clone();
    let err = ledger.post(usd_tx("u3")).unwrap_err();
    assert!(matches!(err, LedgerError::InvalidAmount));
    assert_eq!(ledger.transactions().len(), 0);
    assert_eq!(ledger.debit_balances(), &before_debits);
    assert_eq!(ledger.total_credits(), Decimal::ZERO);
}

#[test]
fn usd_ledger_accepts_usd_transaction() {
    let mut ledger = DoubleEntryLedger::new().with_currency(Currency::Usd);
    ledger.post(usd_tx("u4")).unwrap();
    assert_eq!(ledger.transactions().len(), 1);
    assert_eq!(ledger.total_debits(), Decimal::from(100));
}

proptest! {
    #[test]
    fn any_accepted_money_tx_balances(
        a in 1i64..1_000_000, b in 1i64..1_000_000,
    ) {
        let tx = Transaction::try_from_money_legs(
            "p", ts(), [(cash(), inr(a)), (equity(), inr(b))], [(equity(), inr(a + b))], "",
        ).unwrap();
        let d: Decimal = tx.debits().values().copied().sum();
        let c: Decimal = tx.credits().values().copied().sum();
        prop_assert_eq!(d, c);
    }
}
