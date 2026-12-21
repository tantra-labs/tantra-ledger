//! Journal aggregate invariants (gap 0018, slice A): chart-of-accounts kinds,
//! validated `Transaction` construction, duplicate-id rejection, atomic
//! posting, private balances and `from_log` replay.

use chrono::{DateTime, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use tantra_ledger::journal::{
    AccountCode, AccountKind, DoubleEntryLedger, LedgerError, NormalSide, Transaction,
};

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 9, 15, 0).unwrap()
}

fn legs(items: &[(&str, i64)]) -> BTreeMap<AccountCode, Decimal> {
    items
        .iter()
        .map(|(c, a)| (AccountCode::new(*c), Decimal::from(*a)))
        .collect()
}

fn try_tx(
    id: &str,
    debits: &[(&str, i64)],
    credits: &[(&str, i64)],
) -> Result<Transaction, LedgerError> {
    Transaction::try_new(id, fixed_now(), legs(debits), legs(credits), "test")
}

fn tx(id: &str, debits: &[(&str, i64)], credits: &[(&str, i64)]) -> Transaction {
    try_tx(id, debits, credits).expect("valid test transaction")
}

fn deposit(id: &str, amount: i64) -> Transaction {
    tx(
        id,
        &[(AccountCode::CASH_AT_BROKER, amount)],
        &[(AccountCode::OPENING_CAPITAL, amount)],
    )
}

#[test]
fn account_kind_from_code_prefix() {
    let kind = |c: &str| AccountCode::new(c).kind();
    assert_eq!(kind(AccountCode::CASH_AT_BROKER), Some(AccountKind::Asset));
    assert_eq!(
        kind(AccountCode::LIABILITIES_MARGIN_PAYABLE),
        Some(AccountKind::Liability)
    );
    assert_eq!(
        kind(AccountCode::OPENING_CAPITAL),
        Some(AccountKind::Equity)
    );
    assert_eq!(
        kind(AccountCode::INCOME_REALIZED_PNL),
        Some(AccountKind::Income)
    );
    assert_eq!(
        kind(AccountCode::EXPENSES_TAXES_STT),
        Some(AccountKind::Expense)
    );
    assert_eq!(kind("Bogus:Thing"), None);
    assert_eq!(kind(""), None);
}

#[test]
fn account_kind_normal_side() {
    assert_eq!(AccountKind::Asset.normal_side(), NormalSide::Debit);
    assert_eq!(AccountKind::Expense.normal_side(), NormalSide::Debit);
    assert_eq!(AccountKind::Liability.normal_side(), NormalSide::Credit);
    assert_eq!(AccountKind::Equity.normal_side(), NormalSide::Credit);
    assert_eq!(AccountKind::Income.normal_side(), NormalSide::Credit);
}

#[test]
fn account_code_try_new_validates() {
    assert!(AccountCode::try_new("Assets:Cash:Petty").is_ok());
    assert!(AccountCode::try_new("Equity").is_ok());
    for bad in [
        "",
        "Bogus:X",
        "Assets::Cash",
        "Assets:",
        ":Assets",
        "assets:cash",
    ] {
        assert!(
            matches!(AccountCode::try_new(bad), Err(LedgerError::UnknownAccount(c)) if c == bad),
            "{bad:?} should be rejected"
        );
    }
}

#[test]
fn transaction_try_new_accepts_valid() {
    let t = Transaction::try_new(
        "t1",
        fixed_now(),
        legs(&[(AccountCode::CASH_AT_BROKER, 10)]),
        legs(&[(AccountCode::OPENING_CAPITAL, 10)]),
        "ok",
    );
    assert!(t.is_ok());
}

#[test]
fn transaction_try_new_rejects_invalid() {
    let cash = (AccountCode::CASH_AT_BROKER, 10);
    let cap = (AccountCode::OPENING_CAPITAL, 10);
    let mk = |id: &str, d: &[(&str, i64)], c: &[(&str, i64)]| {
        Transaction::try_new(id, fixed_now(), legs(d), legs(c), "x")
    };
    assert!(matches!(
        mk("  ", &[cash], &[cap]),
        Err(LedgerError::InvalidAmount)
    ));
    assert!(matches!(mk("t", &[], &[]), Err(LedgerError::InvalidAmount)));
    assert!(matches!(
        mk("t", &[cash], &[]),
        Err(LedgerError::InvalidAmount)
    ));
    assert!(matches!(
        mk("t", &[], &[cap]),
        Err(LedgerError::InvalidAmount)
    ));
    assert!(matches!(
        mk(
            "t",
            &[(AccountCode::CASH_AT_BROKER, 0)],
            &[(AccountCode::OPENING_CAPITAL, 0)]
        ),
        Err(LedgerError::InvalidAmount)
    ));
    assert!(matches!(
        mk("t", &[cash], &[(AccountCode::OPENING_CAPITAL, 9)]),
        Err(LedgerError::InvalidAmount)
    ));
    assert!(matches!(
        mk("t", &[("Nope:Acct", 10)], &[cap]),
        Err(LedgerError::UnknownAccount(c)) if c == "Nope:Acct"
    ));
}

#[test]
fn empty_transaction_unconstructible() {
    let ledger = DoubleEntryLedger::new();
    assert!(try_tx("e", &[], &[]).is_err());
    assert!(ledger.transactions().is_empty());
}

#[test]
fn zero_leg_rejected() {
    let zero = try_tx(
        "z",
        &[(AccountCode::CASH_AT_BROKER, 0)],
        &[(AccountCode::OPENING_CAPITAL, 0)],
    );
    assert!(matches!(zero, Err(LedgerError::InvalidAmount)));
    let ledger = DoubleEntryLedger::new();
    assert!(ledger.transactions().is_empty());
}

#[test]
fn unknown_account_rejected_without_mutation() {
    let ledger = DoubleEntryLedger::new();
    let bad = try_tx(
        "u",
        &[("Mystery:Account", 5)],
        &[(AccountCode::OPENING_CAPITAL, 5)],
    );
    assert!(matches!(bad, Err(LedgerError::UnknownAccount(_))));
    assert!(ledger.debit_balances().is_empty());
    assert!(ledger.credit_balances().is_empty());
    assert!(ledger.transactions().is_empty());
}

#[test]
fn duplicate_id_rejected_and_balances_unchanged() {
    let mut ledger = DoubleEntryLedger::new();
    ledger.post(deposit("dup", 100)).unwrap();
    let debits_before = ledger.debit_balances().clone();
    let credits_before = ledger.credit_balances().clone();

    let res = ledger.post(deposit("dup", 50));
    assert!(matches!(res, Err(LedgerError::DuplicateEntry(id)) if id == "dup"));
    assert_eq!(ledger.debit_balances(), &debits_before);
    assert_eq!(ledger.credit_balances(), &credits_before);
    assert_eq!(ledger.transactions().len(), 1);
    assert_eq!(ledger.cash_balance(), Decimal::from(100));
}

#[test]
fn record_helpers_reject_reused_id() {
    let mut ledger = DoubleEntryLedger::new();
    ledger
        .record_opening_capital("same", fixed_now(), Decimal::from(10))
        .unwrap();
    assert!(matches!(
        ledger.record_opening_capital("same", fixed_now(), Decimal::from(10)),
        Err(LedgerError::DuplicateEntry(_))
    ));
}

#[test]
fn from_log_matches_incremental_ledger() {
    let txs = vec![
        deposit("a", 1000),
        tx(
            "b",
            &[(AccountCode::HOLDINGS_EQUITY_DELIVERY, 400)],
            &[(AccountCode::CASH_AT_BROKER, 400)],
        ),
        tx(
            "c",
            &[(AccountCode::EXPENSES_BROKERAGE, 7)],
            &[(AccountCode::CASH_AT_BROKER, 7)],
        ),
    ];
    let mut inc = DoubleEntryLedger::new();
    for t in &txs {
        inc.post(t.clone()).unwrap();
    }
    let replayed = DoubleEntryLedger::from_log(txs.clone()).unwrap();
    assert_eq!(replayed.debit_balances(), inc.debit_balances());
    assert_eq!(replayed.credit_balances(), inc.credit_balances());
    assert_eq!(replayed.transactions(), inc.transactions());
    assert_eq!(replayed.transactions(), txs.as_slice());
}

#[test]
fn from_log_propagates_errors() {
    assert!(matches!(
        DoubleEntryLedger::from_log(vec![deposit("x", 1), deposit("x", 2)]),
        Err(LedgerError::DuplicateEntry(_))
    ));
    assert!(try_tx("e", &[], &[]).is_err());
    assert!(
        DoubleEntryLedger::from_log(Vec::<Transaction>::new())
            .unwrap()
            .transactions()
            .is_empty()
    );
}

const CHART: [&str; 8] = [
    AccountCode::CASH_AT_BROKER,
    AccountCode::HOLDINGS_EQUITY_DELIVERY,
    AccountCode::LIABILITIES_MARGIN_PAYABLE,
    AccountCode::OPENING_CAPITAL,
    AccountCode::EXPENSES_BROKERAGE,
    AccountCode::EXPENSES_TAXES_STT,
    AccountCode::INCOME_REALIZED_PNL,
    AccountCode::EXPENSES_DP_CHARGES,
];

/// One balanced transaction: 1-2 debit accounts, 1-2 credit accounts, cents.
fn arb_tx(idx: usize) -> impl Strategy<Value = Transaction> {
    (
        prop::collection::vec((0usize..CHART.len(), 1i64..1_000_000), 1..=2),
        prop::collection::vec(0usize..CHART.len(), 1..=2),
    )
        .prop_map(move |(debit_legs, credit_accts)| {
            let mut debits: BTreeMap<AccountCode, Decimal> = BTreeMap::new();
            for (a, cents) in &debit_legs {
                *debits.entry(AccountCode::new(CHART[*a])).or_default() += Decimal::new(*cents, 2);
            }
            let total: Decimal = debits.values().copied().sum();
            // Split the total across credit accounts: first gets floor half
            // (kept > 0 when two accounts), the last gets the remainder.
            let mut credit_set: Vec<usize> = credit_accts;
            credit_set.sort_unstable();
            credit_set.dedup();
            let mut credits: BTreeMap<AccountCode, Decimal> = BTreeMap::new();
            if credit_set.len() == 1 || total < Decimal::new(2, 2) {
                credits.insert(AccountCode::new(CHART[credit_set[0]]), total);
            } else {
                let first = (total / Decimal::from(2))
                    .round_dp(2)
                    .max(Decimal::new(1, 2));
                let first = first.min(total - Decimal::new(1, 2));
                credits.insert(AccountCode::new(CHART[credit_set[0]]), first);
                credits.insert(AccountCode::new(CHART[credit_set[1]]), total - first);
            }
            Transaction::try_new(
                format!("p{idx}"),
                Utc.with_ymd_and_hms(2026, 1, 2, 9, 15, 0).unwrap(),
                debits,
                credits,
                "prop",
            )
            .expect("generated transaction is balanced")
        })
}

fn arb_log() -> impl Strategy<Value = Vec<Transaction>> {
    (1usize..12).prop_flat_map(|n| (0..n).map(arb_tx).collect::<Vec<_>>())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn balanced_sequences_keep_books_balanced_and_replay_equal(log in arb_log()) {
        let mut ledger = DoubleEntryLedger::new();
        for t in &log {
            prop_assert!(ledger.post(t.clone()).is_ok());
            prop_assert_eq!(ledger.total_debits(), ledger.total_credits());
        }
        prop_assert!(ledger.verify_double_entry_balance());

        let replayed = DoubleEntryLedger::from_log(log.clone()).unwrap();
        prop_assert_eq!(replayed.debit_balances(), ledger.debit_balances());
        prop_assert_eq!(replayed.credit_balances(), ledger.credit_balances());
        prop_assert_eq!(replayed.transactions(), ledger.transactions());
        prop_assert_eq!(replayed.total_debits(), replayed.total_credits());
    }
}

fn deposit_json() -> serde_json::Value {
    serde_json::to_value(deposit("w", 10)).expect("serialize")
}

#[test]
fn deserializing_unbalanced_transaction_fails() {
    let mut v = deposit_json();
    v["credits"][AccountCode::OPENING_CAPITAL] = serde_json::Value::String("9".to_string());
    assert!(serde_json::from_value::<Transaction>(v).is_err());
}

#[test]
fn deserializing_empty_credits_fails() {
    let mut v = deposit_json();
    v["credits"] = serde_json::json!({});
    assert!(serde_json::from_value::<Transaction>(v).is_err());
}

#[test]
fn deserializing_unknown_account_fails() {
    let mut v = deposit_json();
    v["debits"] = serde_json::json!({ "Mystery:Account": "10" });
    assert!(serde_json::from_value::<Transaction>(v).is_err());
}

#[test]
fn valid_transaction_json_round_trips() {
    let t = deposit("w", 10);
    let back: Transaction = serde_json::from_value(deposit_json()).expect("round trip");
    assert_eq!(back, t);
    assert_eq!(back.id(), "w");
}

#[test]
fn unitemized_fees_are_part_of_the_accounting_identity() {
    let mut ledger = DoubleEntryLedger::new();
    let leg =
        |code: &str, amount: i64| BTreeMap::from([(AccountCode::new(code), Decimal::from(amount))]);
    let ts = chrono::DateTime::UNIX_EPOCH;
    let deposit = Transaction::try_new(
        "deposit",
        ts,
        leg(AccountCode::CASH_AT_BROKER, 1000),
        leg(AccountCode::OPENING_CAPITAL, 1000),
        "deposit",
    );
    ledger.post(deposit.unwrap()).unwrap();
    let fee = Transaction::try_new(
        "fee",
        ts,
        leg(AccountCode::EXPENSES_FEES_UNITEMIZED, 7),
        leg(AccountCode::CASH_AT_BROKER, 7),
        "fee",
    );
    ledger.post(fee.unwrap()).unwrap();
    assert_eq!(ledger.unitemized_fees(), Decimal::from(7));
    assert_eq!(ledger.verify_accounting_identity(), Ok(()));
}
