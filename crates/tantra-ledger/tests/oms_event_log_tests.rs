//! OMS event log + snapshot (gap 0019, slice A): serde round trips, replay
//! equivalence, snapshot restore validation, golden log.

use chrono::{DateTime, Duration, TimeZone, Utc};
use proptest::prelude::*;
use tantra_core::{Exchange, FillReport, InstrumentId, OrderSide, OrderStatus, Price, Quantity};
use tantra_ledger::oms::{
    ClientOrderId, OMS_SNAPSHOT_SCHEMA_VERSION, OrderBookSnapshot, OrderEvent, OrderLogError,
    OrderLogRecord, OrderStateMachine,
};
use uuid::Uuid;

const GOLDEN: &str = include_str!("golden/oms_event_log_v1.json");

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn at(secs: i64) -> DateTime<Utc> {
    t0() + Duration::seconds(secs)
}

fn uuid() -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + 19)
}

fn cid() -> ClientOrderId {
    ClientOrderId::from_uuid(uuid())
}

fn fill(id: &str, qty: u64) -> FillReport {
    FillReport::new(
        id,
        "order-19",
        uuid(),
        InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        OrderSide::Buy,
        Price::from_rupees("100.5").unwrap(),
        Quantity::from_u64(qty),
        "ALGO",
        t0(),
        "acct-1",
    )
}

fn registered(target: u64) -> OrderLogRecord {
    OrderLogRecord::Registered {
        client_order_id: cid(),
        client_order_uuid: uuid(),
        order_id: "OMS-19".to_string(),
        initial_state: OrderStatus::PendingNew,
        target_quantity: Quantity::from_u64(target),
        at: t0(),
        spec: None,
    }
}

fn applied(event: OrderEvent, secs: i64) -> OrderLogRecord {
    OrderLogRecord::Applied {
        client_order_id: cid(),
        event,
        at: at(secs),
    }
}

fn golden_log() -> Vec<OrderLogRecord> {
    vec![
        registered(10),
        applied(OrderEvent::Ack, 1),
        applied(OrderEvent::Fill(Box::new(fill("e1", 3))), 2),
        applied(OrderEvent::Fill(Box::new(fill("e2", 2))), 3),
        applied(OrderEvent::CancelRequested, 4),
        applied(OrderEvent::CancelAcked, 5),
        applied(OrderEvent::Fill(Box::new(fill("e3", 1))), 6),
    ]
}

#[test]
fn every_event_variant_round_trips() {
    let events = vec![
        OrderEvent::Ack,
        OrderEvent::Reject,
        OrderEvent::Fill(Box::new(fill("e1", 2))),
        OrderEvent::CancelRequested,
        OrderEvent::CancelAcked,
        OrderEvent::CancelRejected,
        OrderEvent::Expire,
    ];
    for e in events {
        let json = serde_json::to_string(&e).expect("serialize event");
        let back: OrderEvent = serde_json::from_str(&json).expect("deserialize event");
        assert_eq!(e, back);
    }
}

#[test]
fn both_record_variants_round_trip() {
    for r in [registered(10), applied(OrderEvent::Ack, 1)] {
        let json = serde_json::to_string(&r).expect("serialize record");
        let back: OrderLogRecord = serde_json::from_str(&json).expect("deserialize record");
        assert_eq!(r, back);
    }
}

#[test]
fn from_events_matches_incremental_application() {
    let log = golden_log();
    let mut live = OrderStateMachine::new();
    live.register_request_ids(
        cid(),
        uuid(),
        "OMS-19",
        OrderStatus::PendingNew,
        Quantity::from_u64(10),
        t0(),
    )
    .expect("register");
    live.apply(&cid(), &OrderEvent::Ack, at(1)).expect("ack");
    live.apply(&cid(), &OrderEvent::Fill(Box::new(fill("e1", 3))), at(2))
        .expect("fill1");
    live.apply(&cid(), &OrderEvent::Fill(Box::new(fill("e2", 2))), at(3))
        .expect("fill2");
    live.apply(&cid(), &OrderEvent::CancelRequested, at(4))
        .expect("cancel req");
    live.apply(&cid(), &OrderEvent::CancelAcked, at(5))
        .expect("cancel ack");
    live.apply(&cid(), &OrderEvent::Fill(Box::new(fill("e3", 1))), at(6))
        .expect("late fill");
    let replayed = OrderStateMachine::from_events(log).expect("replay");
    assert_eq!(live.to_snapshot(), replayed.to_snapshot());
}

#[test]
fn snapshot_json_restore_round_trip() {
    let m = OrderStateMachine::from_events(golden_log()).expect("replay");
    let snap = m.to_snapshot();
    assert_eq!(snap.schema_version, OMS_SNAPSHOT_SCHEMA_VERSION);
    let json = serde_json::to_string(&snap).expect("serialize");
    let back = serde_json::from_str(&json).expect("deserialize");
    let restored = OrderStateMachine::restore(back).expect("restore");
    assert_eq!(restored.to_snapshot(), snap);
}

#[test]
fn restore_rejects_wrong_schema_version() {
    let mut snap = OrderStateMachine::from_events(golden_log())
        .expect("replay")
        .to_snapshot();
    snap.schema_version = 99;
    assert_eq!(
        OrderStateMachine::restore(snap).err(),
        Some(OrderLogError::UnsupportedSchemaVersion {
            found: 99,
            supported: OMS_SNAPSHOT_SCHEMA_VERSION
        })
    );
}

#[test]
fn restore_rejects_duplicate_ids() {
    let mut snap = OrderStateMachine::from_events(golden_log())
        .expect("replay")
        .to_snapshot();
    let dup = snap.orders[0].clone();
    snap.orders.push(dup);
    assert!(matches!(
        OrderStateMachine::restore(snap),
        Err(OrderLogError::Invalid(_))
    ));
}

#[test]
fn tampered_overfilled_snapshot_fails_to_deserialize() {
    let snap = OrderStateMachine::from_events(vec![registered(10)])
        .expect("replay")
        .to_snapshot();
    let mut v = serde_json::to_value(&snap).expect("serialize");
    v["orders"][0]["filled_quantity"] = serde_json::to_value(Quantity::from_u64(11)).expect("qty");
    assert!(serde_json::from_value::<OrderBookSnapshot>(v).is_err());
}

#[test]
fn restore_rejects_cancel_request_on_unknown_or_terminal_order() {
    let mut snap = OrderStateMachine::from_events(golden_log())
        .expect("replay")
        .to_snapshot();
    // Order is terminal (Cancelled) after the golden log.
    snap.cancel_requested.push(cid());
    assert!(matches!(
        OrderStateMachine::restore(snap),
        Err(OrderLogError::Invalid(_))
    ));
    let mut snap2 = OrderStateMachine::new().to_snapshot();
    snap2.cancel_requested.push(cid());
    assert!(matches!(
        OrderStateMachine::restore(snap2),
        Err(OrderLogError::Invalid(_))
    ));
}

#[test]
fn replay_error_reports_failing_index() {
    // Index 1 targets an unknown order.
    let other = ClientOrderId::from_uuid(Uuid::from_u128(1));
    let log = vec![
        registered(10),
        OrderLogRecord::Applied {
            client_order_id: other,
            event: OrderEvent::Ack,
            at: at(1),
        },
    ];
    match OrderStateMachine::from_events(log) {
        Err(OrderLogError::Replay { index, .. }) => assert_eq!(index, 1),
        other => panic!("expected replay error, got {other:?}"),
    }
}

#[test]
fn late_fill_and_duplicate_fill_survive_replay() {
    let mut log = golden_log();
    // Replayed duplicate of fill e1 (deduped by exec id, still Ok).
    log.push(applied(OrderEvent::Fill(Box::new(fill("e1", 3))), 7));
    let m = OrderStateMachine::from_events(log).expect("replay");
    let e = m.entry(&cid()).expect("entry");
    assert_eq!(e.state(), OrderStatus::Cancelled);
    assert_eq!(e.filled_quantity(), Quantity::from_u64(6));
    assert_eq!(e.exec_ids().len(), 3);
}

#[test]
fn golden_log_replays_to_expected_state() {
    let records: Vec<OrderLogRecord> = serde_json::from_str(GOLDEN).expect("golden parses");
    assert_eq!(records, golden_log(), "golden file matches constructed log");
    let m = OrderStateMachine::from_events(records).expect("replay");
    let e = m.entry(&cid()).expect("entry");
    assert_eq!(e.state(), OrderStatus::Cancelled);
    assert_eq!(e.filled_quantity(), Quantity::from_u64(6));
    assert_eq!(e.target_quantity(), Quantity::from_u64(10));
}

/// Rewrites `tests/golden/oms_event_log_v1.json` from the constructed log.
#[test]
#[ignore = "run manually to regenerate the golden file"]
fn regenerate_golden() {
    let json = serde_json::to_string_pretty(&golden_log()).expect("serialize golden");
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/golden/oms_event_log_v1.json"
    );
    std::fs::write(path, format!("{json}\n")).expect("write golden");
    println!("{json}");
}

#[derive(Debug, Clone)]
enum Op {
    Ack,
    Fill(u64),
    CancelRequested,
    CancelAcked,
    Expire,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Ack),
        (1u64..=5).prop_map(Op::Fill),
        Just(Op::CancelRequested),
        Just(Op::CancelAcked),
        Just(Op::Expire),
    ]
}

proptest! {
    #[test]
    fn replay_equals_live_machine(ops in proptest::collection::vec(op_strategy(), 0..24)) {
        let mut live = OrderStateMachine::new();
        let mut log = vec![registered(10)];
        live.register_request_ids(
            cid(), uuid(), "OMS-19", OrderStatus::PendingNew, Quantity::from_u64(10), t0(),
        ).expect("register");
        let mut next_fill = 0u32;
        for (i, op) in ops.iter().enumerate() {
            let event = match op {
                Op::Ack => OrderEvent::Ack,
                Op::Fill(q) => {
                    next_fill += 1;
                    OrderEvent::Fill(Box::new(fill(&format!("f{next_fill}"), *q)))
                }
                Op::CancelRequested => OrderEvent::CancelRequested,
                Op::CancelAcked => OrderEvent::CancelAcked,
                Op::Expire => OrderEvent::Expire,
            };
            let when = at(i as i64 + 1);
            if live.apply(&cid(), &event, when).is_ok() {
                log.push(OrderLogRecord::Applied {
                    client_order_id: cid(),
                    event,
                    at: when,
                });
            }
        }
        let replayed = OrderStateMachine::from_events(log).expect("replay");
        prop_assert_eq!(live.to_snapshot(), replayed.to_snapshot());
    }
}
