//! Full replace (amend) through the OMS: price, trigger, order type,
//! disclosed quantity, atomic ack, rollback, and snapshot compatibility
//! (gap 0032 item 1, plan 0008 Phase 1).

use chrono::{DateTime, TimeZone, Utc};
use tantra_core::{
    AccountId, Exchange, FillReport, InstrumentId, OrderRequest, OrderSide, OrderStatus, OrderType,
    Price, Product, Quantity,
};
use tantra_ledger::oms::{
    ClientOrderId, OrderBookSnapshot, OrderEntry, OrderEntryParts, OrderError, OrderEvent,
    OrderLogRecord, OrderSpec, OrderStateMachine, ReplaceDelta,
};
use uuid::Uuid;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn uuid() -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + 321)
}

fn cid() -> ClientOrderId {
    ClientOrderId::from_uuid(uuid())
}

fn px(s: &str) -> Price {
    Price::from_rupees(s).unwrap()
}

fn qty(n: u64) -> Quantity {
    Quantity::from_u64(n)
}

fn instrument() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap()
}

fn oms_with(order_type: OrderType, quantity: u64) -> OrderStateMachine {
    let mut oms = OrderStateMachine::new();
    let mut req = OrderRequest::with_id(
        uuid(),
        instrument(),
        OrderSide::Buy,
        order_type,
        qty(quantity),
        "ALGO",
    );
    req.client_id = Some("acct-1".to_string());
    oms.submit_order(&req, now()).expect("submit");
    oms
}

fn fill(id: &str, q: u64) -> FillReport {
    FillReport::new(
        id,
        "order-321",
        uuid(),
        instrument(),
        OrderSide::Buy,
        px("100"),
        qty(q),
        "ALGO",
        now(),
        "acct-1",
    )
}

fn spec(oms: &OrderStateMachine) -> OrderSpec {
    oms.entry(&cid()).unwrap().spec().cloned().expect("spec")
}

#[test]
fn submit_records_spec_from_request() {
    let oms = oms_with(OrderType::Limit(px("100")), 10);
    let s = spec(&oms);
    assert_eq!(s.order_type, OrderType::Limit(px("100")));
    assert_eq!(s.account, Some(AccountId::new("acct-1")));
    assert_eq!(s.product, Product::Delivery);
}

#[test]
fn price_only_modify_applies_on_ack() {
    let mut oms = oms_with(OrderType::Limit(px("100")), 10);
    let delta = ReplaceDelta {
        new_price: Some(px("101")),
        ..ReplaceDelta::default()
    };
    oms.request_modify(&cid(), delta).unwrap();
    assert!(oms.is_replace_pending(&cid()));
    assert_eq!(spec(&oms).order_type, OrderType::Limit(px("100")));
    oms.replace_acked(&cid(), now()).unwrap();
    assert_eq!(spec(&oms).order_type, OrderType::Limit(px("101")));
    assert_eq!(oms.get_target_quantity(&cid()), Some(qty(10)));
}

#[test]
fn trigger_only_modify_on_stop_loss() {
    let mut oms = oms_with(OrderType::StopLoss(px("95")), 10);
    let delta = ReplaceDelta {
        new_trigger_price: Some(px("96")),
        ..ReplaceDelta::default()
    };
    oms.request_modify(&cid(), delta).unwrap();
    oms.replace_acked(&cid(), now()).unwrap();
    assert_eq!(spec(&oms).order_type, OrderType::StopLoss(px("96")));
}

#[test]
fn order_type_change_with_prices() {
    let mut oms = oms_with(OrderType::Limit(px("100")), 10);
    let delta = ReplaceDelta {
        new_order_type: Some(OrderType::StopLimit {
            trigger: px("95"),
            limit: px("94"),
        }),
        new_trigger_price: Some(px("96")),
        ..ReplaceDelta::default()
    };
    oms.request_modify(&cid(), delta).unwrap();
    oms.replace_acked(&cid(), now()).unwrap();
    assert_eq!(
        spec(&oms).order_type,
        OrderType::StopLimit {
            trigger: px("96"),
            limit: px("94")
        }
    );
}

#[test]
fn disclosed_qty_applies_and_is_bounded() {
    let mut oms = oms_with(OrderType::Limit(px("100")), 10);
    for bad in [qty(0), qty(11)] {
        let delta = ReplaceDelta {
            new_disclosed_qty: Some(bad),
            ..ReplaceDelta::default()
        };
        assert_eq!(
            oms.request_modify(&cid(), delta),
            Err(OrderError::InvalidParameters)
        );
    }
    let delta = ReplaceDelta {
        new_disclosed_qty: Some(qty(2)),
        ..ReplaceDelta::default()
    };
    oms.request_modify(&cid(), delta).unwrap();
    oms.replace_acked(&cid(), now()).unwrap();
    assert_eq!(spec(&oms).disclosed_qty, Some(qty(2)));
}

#[test]
fn invalid_shapes_refused() {
    let mut oms = oms_with(OrderType::Limit(px("100")), 10);
    let trigger_on_limit = ReplaceDelta {
        new_trigger_price: Some(px("99")),
        ..ReplaceDelta::default()
    };
    assert_eq!(
        oms.request_modify(&cid(), trigger_on_limit),
        Err(OrderError::InvalidParameters)
    );
    assert_eq!(
        oms.request_modify(&cid(), ReplaceDelta::default()),
        Err(OrderError::InvalidParameters)
    );
    assert!(!oms.is_replace_pending(&cid()));
}

#[test]
fn ack_applies_quantity_and_spec_atomically() {
    let mut oms = oms_with(OrderType::Limit(px("100")), 10);
    let delta = ReplaceDelta {
        new_quantity: Some(qty(20)),
        new_price: Some(px("102")),
        ..ReplaceDelta::default()
    };
    oms.request_modify(&cid(), delta).unwrap();
    oms.replace_acked(&cid(), now()).unwrap();
    assert_eq!(oms.get_target_quantity(&cid()), Some(qty(20)));
    assert_eq!(spec(&oms).order_type, OrderType::Limit(px("102")));
    assert!(!oms.is_replace_pending(&cid()));
}

#[test]
fn reject_rolls_back() {
    let mut oms = oms_with(OrderType::Limit(px("100")), 10);
    let delta = ReplaceDelta {
        new_quantity: Some(qty(20)),
        new_price: Some(px("102")),
        ..ReplaceDelta::default()
    };
    oms.request_modify(&cid(), delta).unwrap();
    oms.replace_rejected(&cid()).unwrap();
    assert!(!oms.is_replace_pending(&cid()));
    assert_eq!(oms.get_target_quantity(&cid()), Some(qty(10)));
    assert_eq!(spec(&oms).order_type, OrderType::Limit(px("100")));
}

#[test]
fn late_fill_invalidating_quantity_applies_nothing() {
    let mut oms = oms_with(OrderType::Limit(px("100")), 10);
    let delta = ReplaceDelta {
        new_quantity: Some(qty(6)),
        new_price: Some(px("102")),
        ..ReplaceDelta::default()
    };
    oms.request_modify(&cid(), delta).unwrap();
    oms.apply(&cid(), &OrderEvent::Fill(Box::new(fill("f1", 7))), now())
        .unwrap();
    assert_eq!(
        oms.replace_acked(&cid(), now()),
        Err(OrderError::InvalidParameters)
    );
    assert!(!oms.is_replace_pending(&cid()));
    assert_eq!(oms.get_target_quantity(&cid()), Some(qty(10)));
    assert_eq!(spec(&oms).order_type, OrderType::Limit(px("100")));
}

#[test]
fn replace_requested_event_carries_delta_and_replays() {
    let mut oms = oms_with(OrderType::Limit(px("100")), 10);
    let delta = ReplaceDelta {
        new_price: Some(px("103")),
        ..ReplaceDelta::default()
    };
    oms.apply(&cid(), &OrderEvent::ReplaceRequested(delta.clone()), now())
        .unwrap();
    assert_eq!(oms.pending_modify(&cid()), Some(&delta));
}

#[test]
fn old_replace_requested_json_still_parses() {
    let ev: OrderEvent =
        serde_json::from_str(r#"{"type":"replace_requested","new_quantity":"10"}"#).unwrap();
    assert_eq!(
        ev,
        OrderEvent::ReplaceRequested(ReplaceDelta::quantity(qty(10)))
    );
    let round = serde_json::to_string(&ev).unwrap();
    assert!(round.contains("replace_requested") && !round.contains("new_price"));
}

#[test]
fn v2_snapshot_round_trips_pending_modify() {
    let mut oms = oms_with(OrderType::Limit(px("100")), 10);
    let delta = ReplaceDelta {
        new_price: Some(px("104")),
        ..ReplaceDelta::default()
    };
    oms.request_modify(&cid(), delta.clone()).unwrap();
    let snap = oms.to_snapshot();
    assert_eq!(snap.schema_version, 3);
    assert!(snap.pending_replace.is_empty());
    let json = serde_json::to_string(&snap).unwrap();
    let restored =
        OrderStateMachine::restore(serde_json::from_str::<OrderBookSnapshot>(&json).unwrap())
            .unwrap();
    assert_eq!(restored.pending_modify(&cid()), Some(&delta));
    assert_eq!(
        restored.entry(&cid()).unwrap().spec(),
        oms.entry(&cid()).unwrap().spec()
    );
}

#[test]
fn v1_snapshot_json_restores_with_legacy_pending_quantity() {
    let json = format!(
        r#"{{"schema_version":1,"orders":[{{"client_order_id":"{c}","client_order_uuid":"{u}","order_id":"OMS-1","state":"new","target_quantity":"10","filled_quantity":"0","created_at":"2026-01-02T10:00:00Z","updated_at":"2026-01-02T10:00:00Z","avg_fill_price":null,"total_fees":{{"amount":"0","currency":"Inr"}},"total_commission":{{"amount":"0","currency":"Inr"}},"exec_ids":[]}}],"cancel_requested":[],"pending_replace":[["{c}","15"]]}}"#,
        c = cid(),
        u = uuid()
    );
    let snap: OrderBookSnapshot = serde_json::from_str(&json).expect("v1 parses");
    let oms = OrderStateMachine::restore(snap).expect("v1 restores");
    assert_eq!(oms.pending_replace_quantity(&cid()), Some(qty(15)));
    assert!(oms.entry(&cid()).unwrap().spec().is_none());
}

#[test]
fn unsupported_snapshot_version_refused() {
    let mut snap = OrderStateMachine::new().to_snapshot();
    snap.schema_version = 4;
    assert!(OrderStateMachine::restore(snap).is_err());
}

#[test]
fn legacy_entry_without_spec_still_amends_quantity() {
    let json = format!(
        r#"{{"client_order_id":"{c}","client_order_uuid":"{u}","order_id":"OMS-1","state":"new","target_quantity":"10","filled_quantity":"0","created_at":"2026-01-02T10:00:00Z","updated_at":"2026-01-02T10:00:00Z","avg_fill_price":null,"total_fees":{{"amount":"0","currency":"Inr"}},"total_commission":{{"amount":"0","currency":"Inr"}},"exec_ids":[]}}"#,
        c = cid(),
        u = uuid()
    );
    let parts: OrderEntryParts = serde_json::from_str(&json).expect("old parts parse");
    assert!(parts.spec.is_none());
    let entry = OrderEntry::restore(parts).unwrap();
    let mut oms = OrderStateMachine::new();
    oms.register_order(entry).unwrap();
    oms.request_replace(&cid(), qty(12)).unwrap();
    oms.replace_acked(&cid(), now()).unwrap();
    assert_eq!(oms.get_target_quantity(&cid()), Some(qty(12)));
}

#[test]
fn old_registered_log_record_json_parses() {
    let json = format!(
        r#"{{"type":"registered","client_order_id":"{c}","client_order_uuid":"{u}","order_id":"OMS-1","initial_state":"pending_new","target_quantity":"10","at":"2026-01-02T10:00:00Z"}}"#,
        c = cid(),
        u = uuid()
    );
    let rec: OrderLogRecord = serde_json::from_str(&json).expect("old record parses");
    let oms = OrderStateMachine::from_events([rec]).unwrap();
    assert_eq!(oms.get_state(&cid()), Some(OrderStatus::PendingNew));
}
