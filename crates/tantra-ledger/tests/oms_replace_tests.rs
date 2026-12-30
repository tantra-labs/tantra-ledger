//! Replace (quantity amend) events (gap 0016 slice C).

use chrono::{DateTime, TimeZone, Utc};
use tantra_core::{Exchange, FillReport, InstrumentId, OrderSide, OrderStatus, Price, Quantity};
use tantra_ledger::oms::{
    ClientOrderId, OrderBookSnapshot, OrderError, OrderEvent, OrderStateMachine, ReplaceDelta,
};
use uuid::Uuid;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn uuid() -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + 79)
}

fn oms_in(state: OrderStatus, target: u64) -> (OrderStateMachine, ClientOrderId) {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(uuid());
    oms.register_request_ids(
        cid,
        uuid(),
        "OMS-79",
        state,
        Quantity::from_u64(target),
        now(),
    )
    .expect("register ok");
    (oms, cid)
}

fn fill(id: &str, qty: u64) -> FillReport {
    FillReport::new(
        id,
        "order-79",
        uuid(),
        InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        OrderSide::Buy,
        Price::from_rupees("100").unwrap(),
        Quantity::from_u64(qty),
        "ALGO",
        now(),
        "acct-1",
    )
}

fn replace(q: u64) -> OrderEvent {
    OrderEvent::ReplaceRequested(ReplaceDelta::quantity(Quantity::from_u64(q)))
}

fn do_fill(oms: &mut OrderStateMachine, cid: &ClientOrderId, id: &str, qty: u64) {
    oms.apply(cid, &OrderEvent::Fill(Box::new(fill(id, qty))), now())
        .expect("fill ok");
}

#[test]
fn replace_happy_path_raises_target() {
    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    do_fill(&mut oms, &cid, "f1", 4);
    oms.apply(&cid, &replace(15), now()).unwrap();
    assert!(oms.is_replace_pending(&cid));
    assert_eq!(
        oms.pending_replace_quantity(&cid),
        Some(Quantity::from_u64(15))
    );
    oms.apply(&cid, &OrderEvent::ReplaceAcked, now()).unwrap();
    assert!(!oms.is_replace_pending(&cid));
    do_fill(&mut oms, &cid, "f2", 11);
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::Filled));
}

#[test]
fn replace_rejected_keeps_target() {
    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    oms.apply(&cid, &replace(15), now()).unwrap();
    oms.apply(&cid, &OrderEvent::ReplaceRejected, now())
        .unwrap();
    assert!(!oms.is_replace_pending(&cid));
    do_fill(&mut oms, &cid, "f1", 10);
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::Filled));
}

#[test]
fn replace_below_or_at_filled_or_zero_is_invalid() {
    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    do_fill(&mut oms, &cid, "f1", 4);
    assert_eq!(
        oms.apply(&cid, &replace(3), now()),
        Err(OrderError::InvalidParameters)
    );
    assert_eq!(
        oms.apply(&cid, &replace(4), now()),
        Err(OrderError::InvalidParameters)
    );
    assert_eq!(
        oms.apply(&cid, &replace(0), now()),
        Err(OrderError::InvalidParameters)
    );
    assert!(!oms.is_replace_pending(&cid));
}

#[test]
fn replace_on_terminal_order_is_not_active() {
    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    oms.apply(&cid, &OrderEvent::CancelAcked, now()).unwrap();
    assert!(matches!(
        oms.apply(&cid, &replace(20), now()),
        Err(OrderError::OrderNotActive { .. })
    ));
}

#[test]
fn ack_without_pending_is_invalid() {
    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    assert_eq!(
        oms.apply(&cid, &OrderEvent::ReplaceAcked, now()),
        Err(OrderError::InvalidParameters)
    );
}

#[test]
fn ack_revalidates_after_late_fill() {
    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    oms.apply(&cid, &replace(6), now()).unwrap();
    do_fill(&mut oms, &cid, "f1", 7);
    assert_eq!(
        oms.apply(&cid, &OrderEvent::ReplaceAcked, now()),
        Err(OrderError::InvalidParameters)
    );
    assert!(!oms.is_replace_pending(&cid));
}

#[test]
fn pending_cleared_on_terminal() {
    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    oms.apply(&cid, &replace(15), now()).unwrap();
    oms.apply(&cid, &OrderEvent::CancelAcked, now()).unwrap();
    assert!(!oms.is_replace_pending(&cid));

    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    oms.apply(&cid, &replace(15), now()).unwrap();
    do_fill(&mut oms, &cid, "f1", 10);
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::Filled));
    assert!(!oms.is_replace_pending(&cid));
}

#[test]
fn snapshot_round_trip_preserves_pending_replace() {
    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    oms.apply(&cid, &replace(15), now()).unwrap();
    let snap = oms.to_snapshot();
    let json = serde_json::to_string(&snap).unwrap();
    let back: OrderBookSnapshot = serde_json::from_str(&json).unwrap();
    let restored = OrderStateMachine::restore(back).unwrap();
    assert_eq!(
        restored.pending_replace_quantity(&cid),
        Some(Quantity::from_u64(15))
    );
    assert_eq!(restored.to_snapshot(), snap);
}

#[test]
fn old_snapshot_without_field_restores() {
    let (oms, cid) = oms_in(OrderStatus::New, 10);
    let mut v = serde_json::to_value(oms.to_snapshot()).unwrap();
    v.as_object_mut().unwrap().remove("pending_replace");
    let snap: OrderBookSnapshot = serde_json::from_value(v).unwrap();
    let restored = OrderStateMachine::restore(snap).unwrap();
    assert!(!restored.is_replace_pending(&cid));
}

#[test]
fn replay_through_apply_matches_snapshot_restore() {
    let (mut oms, cid) = oms_in(OrderStatus::New, 10);
    oms.apply(&cid, &replace(12), now()).unwrap();
    oms.apply(&cid, &OrderEvent::ReplaceAcked, now()).unwrap();
    oms.apply(&cid, &replace(20), now()).unwrap();
    let restored = OrderStateMachine::restore(oms.to_snapshot()).unwrap();
    assert_eq!(restored.to_snapshot(), oms.to_snapshot());
}
