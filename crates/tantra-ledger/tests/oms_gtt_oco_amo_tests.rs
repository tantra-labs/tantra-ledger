//! GTT book, OCO coupling of working orders, and AMO scheduling
//! (gap 0032 item 2, plan 0008 Phase 1).

use chrono::{DateTime, TimeZone, Utc};
use tantra_core::{
    AlgoId, Exchange, FillReport, GttLeg, GttOrderSpec, GttStatus, GttTriggerKind, InstrumentId,
    OrderRequest, OrderSide, OrderStatus, OrderType, OrderVariety, Price, Product, Quantity,
    VenueOrderId,
};
use tantra_ledger::oms::{
    ClientOrderId, MAX_TRACKED_GTTS, OcoAction, OrderBookSnapshot, OrderError, OrderEvent,
    OrderLogRecord, OrderSpec, OrderStateMachine, ReplaceDelta,
};
use uuid::Uuid;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}
fn px(s: &str) -> Price {
    Price::from_rupees(s).unwrap()
}
fn qty(n: u64) -> Quantity {
    Quantity::from_u64(n)
}
fn inst() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap()
}
fn uid(n: u128) -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + n)
}
fn cid(n: u128) -> ClientOrderId {
    ClientOrderId::from_uuid(uid(n))
}
fn vid(s: &str) -> VenueOrderId {
    VenueOrderId::new(s)
}

fn leg(trigger: &str, q: u64) -> GttLeg {
    GttLeg {
        trigger_price: px(trigger),
        side: OrderSide::Sell,
        order_type: OrderType::Limit(px(trigger)),
        quantity: qty(q),
    }
}
fn single() -> GttOrderSpec {
    GttOrderSpec::try_new(
        inst(),
        GttTriggerKind::Single,
        vec![leg("110", 10)],
        Product::Delivery,
        AlgoId::new("ALGO"),
        None,
    )
    .unwrap()
}
fn oco() -> GttOrderSpec {
    GttOrderSpec::try_new(
        inst(),
        GttTriggerKind::Oco,
        vec![leg("120", 10), leg("90", 10)],
        Product::Delivery,
        AlgoId::new("ALGO"),
        None,
    )
    .unwrap()
}

fn request(n: u128, side: OrderSide, q: u64) -> OrderRequest {
    OrderRequest::with_id(
        uid(n),
        inst(),
        side,
        OrderType::Limit(px("100")),
        qty(q),
        "ALGO",
    )
}

/// Two acknowledged working orders (ids 1 and 2) of `q` shares, OCO-linked.
fn linked(q: u64) -> OrderStateMachine {
    let mut oms = OrderStateMachine::new();
    for n in [1, 2] {
        oms.submit_order(&request(n, OrderSide::Sell, q), now())
            .unwrap();
        oms.apply(&cid(n), &OrderEvent::Ack, now()).unwrap();
    }
    oms.link_oco(&cid(1), &cid(2)).unwrap();
    oms
}

fn fill(n: u128, exec: &str, q: u64) -> OrderEvent {
    OrderEvent::Fill(Box::new(FillReport::new(
        exec,
        "o",
        uid(n),
        inst(),
        OrderSide::Sell,
        px("100"),
        qty(q),
        "ALGO",
        now(),
        "acct-1",
    )))
}

// ——— GTT ———

#[test]
fn single_gtt_register_trigger_records_child() {
    let mut oms = OrderStateMachine::new();
    oms.register_gtt(vid("g1"), single(), now()).unwrap();
    assert_eq!(oms.gtt(&vid("g1")).unwrap().status, GttStatus::Active);
    oms.gtt_triggered(&vid("g1"), 0, cid(9), now()).unwrap();
    let g = oms.gtt(&vid("g1")).unwrap();
    assert_eq!(g.status, GttStatus::Triggered);
    assert_eq!(g.triggered_leg, Some(0));
    assert_eq!(g.child_order, Some(cid(9)));
    assert_eq!(oms.gtts().count(), 1);
}

#[test]
fn oco_gtt_trigger_second_leg_and_bad_index() {
    let mut oms = OrderStateMachine::new();
    oms.register_gtt(vid("g"), oco(), now()).unwrap();
    assert!(matches!(
        oms.gtt_triggered(&vid("g"), 2, cid(9), now()),
        Err(OrderError::InvalidGtt(_))
    ));
    oms.gtt_triggered(&vid("g"), 1, cid(9), now()).unwrap();
    assert_eq!(oms.gtt(&vid("g")).unwrap().triggered_leg, Some(1));
}

#[test]
fn duplicate_and_invalid_spec_refused() {
    let mut oms = OrderStateMachine::new();
    oms.register_gtt(vid("g"), single(), now()).unwrap();
    assert!(matches!(
        oms.register_gtt(vid("g"), single(), now()),
        Err(OrderError::GttDuplicate(_))
    ));
    let mut bad = single();
    bad.legs.clear();
    assert!(matches!(
        oms.register_gtt(vid("h"), bad, now()),
        Err(OrderError::InvalidGtt(_))
    ));
    assert!(matches!(
        oms.gtt_cancelled(&vid("zz"), now()),
        Err(OrderError::GttNotFound(_))
    ));
}

#[test]
fn terminal_gtts_are_immutable() {
    let mut oms = OrderStateMachine::new();
    for (i, id) in ["c", "e", "r", "t"].iter().enumerate() {
        oms.register_gtt(vid(id), single(), now()).unwrap();
        match i {
            0 => oms.gtt_cancelled(&vid(id), now()).unwrap(),
            1 => oms.gtt_expired(&vid(id), now()).unwrap(),
            2 => oms.gtt_rejected(&vid(id), now()).unwrap(),
            _ => oms.gtt_triggered(&vid(id), 0, cid(9), now()).unwrap(),
        }
        let not_active = |r: Result<(), OrderError>| {
            assert!(matches!(r, Err(OrderError::GttNotActive { .. })), "{id}");
        };
        not_active(oms.gtt_cancelled(&vid(id), now()));
        not_active(oms.gtt_expired(&vid(id), now()));
        not_active(oms.gtt_rejected(&vid(id), now()));
        not_active(oms.gtt_triggered(&vid(id), 0, cid(9), now()));
        not_active(oms.modify_gtt(&vid(id), single(), now()));
    }
    assert_eq!(oms.gtt(&vid("e")).unwrap().status, GttStatus::Expired);
}

#[test]
fn modify_active_gtt_updates_spec() {
    let mut oms = OrderStateMachine::new();
    oms.register_gtt(vid("g"), single(), now()).unwrap();
    oms.modify_gtt(&vid("g"), oco(), now()).unwrap();
    assert_eq!(oms.gtt(&vid("g")).unwrap().spec.kind, GttTriggerKind::Oco);
}

#[test]
fn gtt_book_cap_and_archive() {
    let mut oms = OrderStateMachine::new();
    for i in 0..MAX_TRACKED_GTTS {
        oms.register_gtt(vid(&format!("g{i}")), single(), now())
            .unwrap();
    }
    assert!(matches!(
        oms.register_gtt(vid("over"), single(), now()),
        Err(OrderError::GttBookFull { .. })
    ));
    oms.gtt_cancelled(&vid("g0"), now()).unwrap();
    let later = now() + chrono::Duration::seconds(1);
    assert_eq!(oms.archive_terminal_gtts(later).len(), 1);
    oms.register_gtt(vid("over"), single(), now()).unwrap();
}

// ——— OCO ———

#[test]
fn full_fill_cancels_sibling() {
    let mut oms = linked(10);
    let t = oms.apply(&cid(1), &fill(1, "x1", 10), now()).unwrap();
    assert_eq!(t.to, OrderStatus::Filled);
    assert_eq!(t.oco_action, Some(OcoAction::CancelSibling(cid(2))));
    assert!(oms.is_cancel_requested(&cid(2)));
    assert_eq!(oms.oco_sibling(&cid(2)), None);
}

#[test]
fn partial_fill_resizes_sibling() {
    let mut oms = linked(10);
    let t = oms.apply(&cid(1), &fill(1, "x1", 4), now()).unwrap();
    assert_eq!(
        t.oco_action,
        Some(OcoAction::ResizeSibling {
            sibling: cid(2),
            new_quantity: qty(6)
        })
    );
    assert!(!oms.is_cancel_requested(&cid(2)));
    assert_eq!(oms.oco_sibling(&cid(1)), Some(cid(2)));
    // Sibling amend acked -> target 6; a further partial of 2 resizes to 4.
    oms.apply(&cid(2), &OrderEvent::ReplaceAcked, now())
        .unwrap();
    assert_eq!(oms.get_target_quantity(&cid(2)), Some(qty(6)));
    let t = oms.apply(&cid(1), &fill(1, "x2", 2), now()).unwrap();
    assert_eq!(
        t.oco_action,
        Some(OcoAction::ResizeSibling {
            sibling: cid(2),
            new_quantity: qty(4)
        })
    );
}

#[test]
fn cancel_of_leg_drops_link() {
    let mut oms = linked(10);
    oms.apply(&cid(1), &OrderEvent::CancelRequested, now())
        .unwrap();
    let t = oms.apply(&cid(1), &OrderEvent::CancelAcked, now()).unwrap();
    assert_eq!(t.oco_action, None);
    assert_eq!(oms.oco_sibling(&cid(2)), None);
    assert!(!oms.is_cancel_requested(&cid(2)));
    assert_eq!(oms.get_state(&cid(2)), Some(OrderStatus::New));
}

#[test]
fn invalid_links_refused() {
    let mut oms = linked(10);
    assert!(matches!(
        oms.link_oco(&cid(1), &cid(1)),
        Err(OrderError::InvalidOcoLink(_))
    ));
    oms.submit_order(&request(3, OrderSide::Sell, 10), now())
        .unwrap();
    assert!(matches!(
        oms.link_oco(&cid(1), &cid(3)),
        Err(OrderError::InvalidOcoLink(_))
    ));
    assert!(matches!(
        oms.link_oco(&cid(3), &cid(77)),
        Err(OrderError::OrderNotFound(_))
    ));
    oms.submit_order(&request(4, OrderSide::Buy, 10), now())
        .unwrap();
    assert!(matches!(
        oms.link_oco(&cid(3), &cid(4)),
        Err(OrderError::InvalidOcoLink(_))
    ));
    oms.apply(&cid(3), &OrderEvent::Reject, now()).unwrap();
    assert!(matches!(
        oms.link_oco(&cid(3), &cid(4)),
        Err(OrderError::OrderNotActive { .. })
    ));
}

// ——— Snapshot ———

#[test]
fn snapshot_v3_round_trips_gtts_and_links() {
    let mut oms = linked(10);
    oms.register_gtt(vid("g"), oco(), now()).unwrap();
    let snap = oms.to_snapshot();
    assert_eq!(snap.schema_version, 3);
    assert_eq!(snap.oco_links.len(), 1);
    let json = serde_json::to_string(&snap).unwrap();
    let back: OrderBookSnapshot = serde_json::from_str(&json).unwrap();
    let restored = OrderStateMachine::restore(back).unwrap();
    assert_eq!(restored.to_snapshot(), snap);
    assert_eq!(restored.oco_sibling(&cid(1)), Some(cid(2)));
    assert_eq!(
        restored.gtt(&vid("g")).unwrap().spec.kind,
        GttTriggerKind::Oco
    );
}

#[test]
fn v2_snapshot_without_new_keys_restores() {
    let oms = linked(10);
    let mut v: serde_json::Value = serde_json::to_value(oms.to_snapshot()).unwrap();
    let o = v.as_object_mut().unwrap();
    o.insert("schema_version".into(), 2.into());
    o.remove("gtts");
    o.remove("oco_links");
    let snap: OrderBookSnapshot = serde_json::from_value(v).unwrap();
    let restored = OrderStateMachine::restore(snap).unwrap();
    assert_eq!(restored.oco_sibling(&cid(1)), None);
    assert_eq!(restored.gtts().count(), 0);
    assert_eq!(restored.get_state(&cid(1)), Some(OrderStatus::New));
}

// ——— Replay ———

#[test]
fn replay_reproduces_links_and_sibling_actions() {
    let live = {
        let mut oms = linked(10);
        oms.apply(&cid(1), &fill(1, "x1", 4), now()).unwrap();
        oms
    };
    let mut records = Vec::new();
    for n in [1, 2] {
        let req = request(n, OrderSide::Sell, 10);
        let e = live.entry(&cid(n)).unwrap();
        records.push(OrderLogRecord::Registered {
            client_order_id: cid(n),
            client_order_uuid: e.client_order_uuid(),
            order_id: e.order_id().to_string(),
            initial_state: OrderStatus::PendingNew,
            target_quantity: qty(10),
            at: now(),
            spec: Some(OrderSpec::from(&req)),
        });
        records.push(OrderLogRecord::Applied {
            client_order_id: cid(n),
            event: OrderEvent::Ack,
            at: now(),
        });
    }
    records.push(OrderLogRecord::OcoLinked {
        a: cid(1),
        b: cid(2),
        at: now(),
    });
    records.push(OrderLogRecord::Applied {
        client_order_id: cid(1),
        event: fill(1, "x1", 4),
        at: now(),
    });
    let replayed = OrderStateMachine::from_events(records).unwrap();
    assert_eq!(replayed.oco_sibling(&cid(1)), Some(cid(2)));
    assert_eq!(replayed.to_snapshot(), live.to_snapshot());
    // Unused import guard: ReplaceDelta is part of the resize contract.
    let _ = ReplaceDelta::quantity(qty(1));
}

// ——— AMO ———

#[test]
fn amo_scheduled_until_ack() {
    let mut oms = OrderStateMachine::new();
    let mut amo = request(1, OrderSide::Buy, 5);
    amo.variety = OrderVariety::Amo;
    oms.submit_order(&amo, now()).unwrap();
    oms.submit_order(&request(2, OrderSide::Buy, 5), now())
        .unwrap();
    let ids: Vec<_> = oms.amo_scheduled().map(|e| e.client_order_id()).collect();
    assert_eq!(ids, vec![cid(1)]);
    assert!(oms.entry(&cid(1)).unwrap().is_amo_scheduled());
    assert!(!oms.entry(&cid(2)).unwrap().is_amo_scheduled());
    oms.apply(&cid(1), &OrderEvent::Ack, now()).unwrap();
    assert_eq!(oms.amo_scheduled().count(), 0);
}
