//! Journal event log + snapshot (gap 0019, slice B).

use chrono::{DateTime, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::str::FromStr;
use tantra_ledger::journal::{
    AccountCode, DoubleEntryLedger, LEDGER_SNAPSHOT_SCHEMA_VERSION, LedgerEvent, LedgerLogError,
    LedgerSnapshot, Transaction,
};

fn ts() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 4, 1, 9, 15, 0).unwrap()
}

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn legs(code: &str, amount: Decimal) -> BTreeMap<AccountCode, Decimal> {
    let mut m = BTreeMap::new();
    m.insert(AccountCode::new(code), amount);
    m
}

fn tx(id: &str, amount: Decimal) -> Transaction {
    Transaction::try_new(
        id,
        ts(),
        legs(AccountCode::CASH_AT_BROKER, amount),
        legs(AccountCode::OPENING_CAPITAL, amount),
        "deposit",
    )
    .unwrap()
}

fn assert_same(a: &DoubleEntryLedger, b: &DoubleEntryLedger) {
    assert_eq!(a.transactions(), b.transactions());
    assert_eq!(a.debit_balances(), b.debit_balances());
    assert_eq!(a.credit_balances(), b.credit_balances());
    assert_eq!(a.total_debits(), b.total_debits());
    assert_eq!(a.total_credits(), b.total_credits());
}

#[test]
fn transaction_json_shape_and_round_trip() {
    let t = tx("t1", dec("1000.50"));
    let v = serde_json::to_value(&t).unwrap();
    assert_eq!(v["id"], "t1");
    assert_eq!(v["debits"]["Assets:Cash:BrokerAccount"], "1000.5");
    assert_eq!(v["credits"]["Equity:OpeningCapital"], "1000.5");
    assert_eq!(v["description"], "deposit");
    let back: Transaction = serde_json::from_value(v).unwrap();
    assert_eq!(back, t);
}

#[test]
fn transaction_rejects_non_string_amount() {
    let json = serde_json::json!({
        "id": "t1",
        "timestamp": "2026-04-01T09:15:00Z",
        "debits": {"Assets:Cash:BrokerAccount": 1000.5},
        "credits": {"Equity:OpeningCapital": "1000.5"},
        "description": "x"
    });
    assert!(serde_json::from_value::<Transaction>(json).is_err());
}

#[test]
fn transaction_rejects_unparseable_amount_string() {
    let json = serde_json::json!({
        "id": "t1",
        "timestamp": "2026-04-01T09:15:00Z",
        "debits": {"Assets:Cash:BrokerAccount": "abc"},
        "credits": {"Equity:OpeningCapital": "1"},
        "description": "x"
    });
    assert!(serde_json::from_value::<Transaction>(json).is_err());
}

#[test]
fn ledger_event_round_trip() {
    let ev = LedgerEvent::Posted {
        transaction: tx("t1", dec("5")),
    };
    let v = serde_json::to_value(&ev).unwrap();
    assert_eq!(v["type"], "posted");
    let back: LedgerEvent = serde_json::from_value(v).unwrap();
    assert_eq!(back, ev);
}

#[test]
fn snapshot_json_restore_equals_original() {
    let mut ledger = DoubleEntryLedger::new();
    ledger.post(tx("t1", dec("100"))).unwrap();
    ledger.post(tx("t2", dec("250.25"))).unwrap();

    let snap = ledger.to_snapshot();
    assert_eq!(snap.schema_version, LEDGER_SNAPSHOT_SCHEMA_VERSION);
    let json = serde_json::to_string(&snap).unwrap();
    let back: LedgerSnapshot = serde_json::from_str(&json).unwrap();
    let restored = DoubleEntryLedger::restore(back).unwrap();

    assert_same(&ledger, &restored);
    assert_eq!(restored.total_debits(), restored.total_credits());
}

#[test]
fn restore_rejects_wrong_schema_version() {
    let snap = LedgerSnapshot {
        schema_version: LEDGER_SNAPSHOT_SCHEMA_VERSION + 1,
        transactions: vec![],
    };
    match DoubleEntryLedger::restore(snap) {
        Err(LedgerLogError::UnsupportedSchemaVersion { found, supported }) => {
            assert_eq!(found, LEDGER_SNAPSHOT_SCHEMA_VERSION + 1);
            assert_eq!(supported, LEDGER_SNAPSHOT_SCHEMA_VERSION);
        }
        other => panic!("expected UnsupportedSchemaVersion, got {other:?}"),
    }
}

#[test]
fn restore_rejects_duplicate_id_with_index() {
    let snap = LedgerSnapshot {
        schema_version: LEDGER_SNAPSHOT_SCHEMA_VERSION,
        transactions: vec![tx("t1", dec("1")), tx("t2", dec("2")), tx("t1", dec("3"))],
    };
    match DoubleEntryLedger::restore(snap) {
        Err(LedgerLogError::Replay { index, .. }) => assert_eq!(index, 2),
        other => panic!("expected Replay, got {other:?}"),
    }
}

#[test]
fn tampered_unbalanced_snapshot_fails_to_deserialize() {
    let snap = LedgerSnapshot {
        schema_version: LEDGER_SNAPSHOT_SCHEMA_VERSION,
        transactions: vec![tx("t1", dec("1")), tx("t2", dec("2"))],
    };
    let mut v = serde_json::to_value(&snap).expect("serialize");
    let credits = v["transactions"][1]["credits"]
        .as_object_mut()
        .expect("credits object");
    let key = credits.keys().next().expect("a credit leg").clone();
    credits.insert(key, serde_json::Value::String("3".to_string()));
    assert!(serde_json::from_value::<LedgerSnapshot>(v).is_err());
}

#[test]
fn from_events_equals_incremental_apply() {
    let events: Vec<LedgerEvent> = ["a", "b", "c"]
        .iter()
        .enumerate()
        .map(|(i, id)| LedgerEvent::Posted {
            transaction: tx(id, Decimal::from(i as i64 + 1)),
        })
        .collect();

    let mut live = DoubleEntryLedger::new();
    for e in &events {
        live.apply(e).unwrap();
    }
    let replayed = DoubleEntryLedger::from_events(events.clone()).unwrap();
    assert_same(&live, &replayed);
}

#[test]
fn from_events_reports_failing_index() {
    let events = vec![
        LedgerEvent::Posted {
            transaction: tx("a", dec("1")),
        },
        LedgerEvent::Posted {
            transaction: tx("a", dec("1")),
        },
    ];
    match DoubleEntryLedger::from_events(events) {
        Err(LedgerLogError::Replay { index, .. }) => assert_eq!(index, 1),
        other => panic!("expected Replay, got {other:?}"),
    }
}

proptest! {
    #[test]
    fn replayed_events_match_live_ledger(
        amounts in proptest::collection::vec((1i64..1_000_000i64, 0u32..4u32), 0..20)
    ) {
        let mut live = DoubleEntryLedger::new();
        let mut events = Vec::new();
        for (i, (mantissa, scale)) in amounts.iter().enumerate() {
            let t = tx(&format!("t{i}"), Decimal::new(*mantissa, *scale));
            live.post(t.clone()).unwrap();
            events.push(LedgerEvent::Posted { transaction: t });
        }
        let json = serde_json::to_string(&events).unwrap();
        let events: Vec<LedgerEvent> = serde_json::from_str(&json).unwrap();
        let replayed = DoubleEntryLedger::from_events(events).unwrap();
        prop_assert_eq!(live.debit_balances(), replayed.debit_balances());
        prop_assert_eq!(live.credit_balances(), replayed.credit_balances());
        prop_assert_eq!(live.transactions(), replayed.transactions());

        let restored = DoubleEntryLedger::restore(live.to_snapshot()).unwrap();
        prop_assert_eq!(restored.total_debits(), restored.total_credits());
        prop_assert!(restored.verify_double_entry_balance());
        prop_assert!(restored.verify_accounting_identity().is_ok());
    }
}

fn usd_tx(id: &str, amount: Decimal) -> Transaction {
    Transaction::try_new_in(
        tantra_core::Currency::Usd,
        id,
        ts(),
        legs(AccountCode::CASH_AT_BROKER, amount),
        legs(AccountCode::OPENING_CAPITAL, amount),
        "deposit",
    )
    .unwrap()
}

#[test]
fn a_non_inr_ledger_restores_from_its_snapshot() {
    let mut ledger = DoubleEntryLedger::new().with_currency(tantra_core::Currency::Usd);
    ledger.post(usd_tx("u1", dec("5"))).unwrap();
    ledger.post(usd_tx("u2", dec("7"))).unwrap();
    let restored = DoubleEntryLedger::restore(ledger.to_snapshot()).unwrap();
    assert_eq!(restored.currency(), tantra_core::Currency::Usd);
    assert_same(&ledger, &restored);
    let from_log = DoubleEntryLedger::from_log(ledger.transactions().to_vec()).unwrap();
    assert_eq!(from_log.currency(), tantra_core::Currency::Usd);
}

#[test]
fn a_log_that_mixes_currencies_is_refused() {
    assert!(DoubleEntryLedger::from_log(vec![tx("t1", dec("1")), usd_tx("u1", dec("1"))]).is_err());
    let snap = LedgerSnapshot {
        schema_version: LEDGER_SNAPSHOT_SCHEMA_VERSION,
        transactions: vec![usd_tx("u1", dec("1")), tx("t1", dec("1"))],
    };
    match DoubleEntryLedger::restore(snap) {
        Err(LedgerLogError::Replay { index, .. }) => assert_eq!(index, 1),
        other => panic!("expected Replay, got {other:?}"),
    }
}
