//! `ClosedTrade::account_id` serde behaviour (runtime gap 0058).

use chrono::NaiveDate;

#[path = "performance_common/mod.rs"]
mod common;
use common::{closed_trade_from_lot, matched_lot};
use tantra_ledger::performance::model::{ClosedTrade, JournalAccountId};

fn trade() -> ClosedTrade {
    let lot = matched_lot("lot-1", "100", "110", 10, 3, false);
    closed_trade_from_lot(&lot, NaiveDate::from_ymd_opt(2026, 3, 10).unwrap())
}

#[test]
fn none_is_not_serialized_and_legacy_json_reads_as_none() {
    let json = serde_json::to_value(trade()).unwrap();
    assert!(json.get("account_id").is_none());
    let back: ClosedTrade = serde_json::from_value(json).unwrap();
    assert_eq!(back.account_id, None);
}

#[test]
fn with_account_round_trips() {
    let t = trade().with_account(JournalAccountId::new("acc-a"));
    let json = serde_json::to_string(&t).unwrap();
    assert!(json.contains("\"account_id\""));
    let back: ClosedTrade = serde_json::from_str(&json).unwrap();
    assert_eq!(back.account_id, Some(JournalAccountId::new("acc-a")));
    assert_eq!(back, t);
}
