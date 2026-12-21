//! Broker acknowledgement and rejection on the OMS (`tantra-runtime` gap
//! 0052): `acknowledge_order` moves `PendingNew -> New` and is a no-op later
//! in the lifecycle; `reject_order` is terminal and refused once terminal or
//! partially filled.

use chrono::{DateTime, TimeZone, Utc};
use tantra_core::{Exchange, FillReport, InstrumentId, OrderSide, OrderStatus, Price, Quantity};
use tantra_ledger::oms::{ClientOrderId, OrderError, OrderStateMachine};
use uuid::Uuid;

fn at(min: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, min, 0).unwrap()
}

fn uuid() -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + 52)
}

fn oms(initial: OrderStatus) -> (OrderStateMachine, ClientOrderId) {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(uuid());
    oms.register_request_ids(
        cid,
        uuid(),
        "OMS-52",
        initial,
        Quantity::from_u64(10),
        at(0),
    )
    .expect("register");
    (oms, cid)
}

fn fill(id: &str, qty: u64) -> FillReport {
    FillReport::new(
        id,
        "B-52",
        uuid(),
        InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        OrderSide::Buy,
        Price::from_rupees("100").unwrap(),
        Quantity::from_u64(qty),
        "ALGO",
        at(1),
        "acct-1",
    )
}

#[test]
fn acknowledge_moves_pending_new_to_new() {
    let (mut oms, cid) = oms(OrderStatus::PendingNew);
    assert_eq!(oms.acknowledge_order(&cid, at(2)), Ok(OrderStatus::New));
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::New));
    assert_eq!(oms.entry(&cid).unwrap().updated_at(), at(2));
    // A repeated ack is a no-op.
    assert_eq!(oms.acknowledge_order(&cid, at(3)), Ok(OrderStatus::New));
    assert_eq!(oms.entry(&cid).unwrap().updated_at(), at(2));
}

#[test]
fn late_acknowledge_leaves_a_filled_order_alone() {
    let (mut oms, cid) = oms(OrderStatus::PendingNew);
    oms.process_fill(&fill("B-52:10", 10), at(1)).expect("fill");
    assert_eq!(oms.acknowledge_order(&cid, at(2)), Ok(OrderStatus::Filled));
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::Filled));
}

#[test]
fn acknowledge_unknown_order_is_not_found() {
    let (mut oms, _) = oms(OrderStatus::PendingNew);
    let other = ClientOrderId::from_uuid(Uuid::from_u128(1));
    assert_eq!(
        oms.acknowledge_order(&other, at(2)),
        Err(OrderError::OrderNotFound(other))
    );
}

#[test]
fn reject_is_terminal_from_pending_new_and_new() {
    for initial in [OrderStatus::PendingNew, OrderStatus::New] {
        let (mut oms, cid) = oms(initial);
        let ack = oms.reject_order(&cid, at(2)).expect("reject");
        assert_eq!(ack.status, OrderStatus::Rejected);
        assert_eq!(oms.get_state(&cid), Some(OrderStatus::Rejected));
        assert!(matches!(
            oms.reject_order(&cid, at(3)),
            Err(OrderError::OrderNotActive {
                status: OrderStatus::Rejected,
                ..
            })
        ));
    }
}

#[test]
fn reject_after_a_partial_fill_is_refused() {
    let (mut oms, cid) = oms(OrderStatus::New);
    oms.process_fill(&fill("B-52:4", 4), at(1)).expect("fill");
    assert!(oms.reject_order(&cid, at(2)).is_err());
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::PartiallyFilled));
}

#[test]
fn cancel_still_works_after_refactor() {
    let (mut oms, cid) = oms(OrderStatus::PendingNew);
    let ack = oms.cancel_order(&cid, at(2)).expect("cancel");
    assert_eq!(ack.status, OrderStatus::Cancelled);
    assert!(matches!(
        oms.cancel_order(&cid, at(3)),
        Err(OrderError::OrderNotActive {
            status: OrderStatus::Cancelled,
            ..
        })
    ));
}
