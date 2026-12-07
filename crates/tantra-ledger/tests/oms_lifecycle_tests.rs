//! Ledger gap 0016 slice A: full OMS lifecycle (ack/fill ordering, expiry,
//! cancel-vs-fill race via the cancel-requested flag, late fills).

use chrono::{DateTime, TimeZone, Utc};
use tantra_core::{Exchange, FillReport, InstrumentId, OrderSide, OrderStatus, Price, Quantity};
use tantra_ledger::oms::{ClientOrderId, FillOutcome, OrderError, OrderStateMachine};
use uuid::Uuid;

fn at(min: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, min, 0).unwrap()
}

fn uuid() -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + 16)
}

fn oms(initial: OrderStatus) -> (OrderStateMachine, ClientOrderId) {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(uuid());
    oms.register_request_ids(
        cid,
        uuid(),
        "OMS-16",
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
        "B-16",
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
fn ack_then_fill() {
    let (mut oms, cid) = oms(OrderStatus::PendingNew);
    assert_eq!(oms.acknowledge_order(&cid, at(1)), Ok(OrderStatus::New));
    assert_eq!(
        oms.process_fill(&fill("f1", 4), at(2)),
        Ok(FillOutcome::Applied {
            state: OrderStatus::PartiallyFilled,
            fully_filled: false
        })
    );
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::PartiallyFilled));
}

#[test]
fn partial_fill_before_ack_then_ack_is_noop() {
    let (mut oms, cid) = oms(OrderStatus::PendingNew);
    assert!(matches!(
        oms.process_fill(&fill("f1", 4), at(1)),
        Ok(FillOutcome::Applied {
            state: OrderStatus::PartiallyFilled,
            ..
        })
    ));
    assert_eq!(
        oms.acknowledge_order(&cid, at(2)),
        Ok(OrderStatus::PartiallyFilled)
    );
}

#[test]
fn full_fill_before_ack() {
    let (mut oms, cid) = oms(OrderStatus::PendingNew);
    assert_eq!(
        oms.process_fill(&fill("f1", 10), at(1)),
        Ok(FillOutcome::Applied {
            state: OrderStatus::Filled,
            fully_filled: true
        })
    );
    assert_eq!(oms.acknowledge_order(&cid, at(2)), Ok(OrderStatus::Filled));
}

#[test]
fn expire_from_new_and_partially_filled_and_pending() {
    for prefill in [None, Some(3u64)] {
        let (mut oms, cid) = oms(OrderStatus::New);
        if let Some(q) = prefill {
            oms.process_fill(&fill("f1", q), at(1)).expect("fill");
        }
        let ack = oms.expire_order(&cid, at(2)).expect("expire");
        assert_eq!(ack.status, OrderStatus::Expired);
        assert_eq!(oms.get_state(&cid), Some(OrderStatus::Expired));
    }
    let (mut oms, cid) = oms(OrderStatus::PendingNew);
    assert_eq!(
        oms.expire_order(&cid, at(2)).expect("expire").status,
        OrderStatus::Expired
    );
}

#[test]
fn expire_terminal_is_not_active() {
    let (mut oms, cid) = oms(OrderStatus::New);
    oms.process_fill(&fill("f1", 10), at(1)).expect("fill");
    assert!(matches!(
        oms.expire_order(&cid, at(2)),
        Err(OrderError::OrderNotActive {
            status: OrderStatus::Filled,
            ..
        })
    ));
}

#[test]
fn request_cancel_then_fill_then_cancel_acked() {
    let (mut oms, cid) = oms(OrderStatus::New);
    assert!(!oms.is_cancel_requested(&cid));
    oms.request_cancel(&cid, at(1)).expect("request");
    assert!(oms.is_cancel_requested(&cid));
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::New));
    assert!(matches!(
        oms.process_fill(&fill("f1", 4), at(2)),
        Ok(FillOutcome::Applied { .. })
    ));
    let ack = oms.cancel_acked(&cid, at(3)).expect("cancel acked");
    assert_eq!(ack.status, OrderStatus::Cancelled);
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::Cancelled));
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::from_u64(4)));
    assert!(!oms.is_cancel_requested(&cid));
}

#[test]
fn request_cancel_is_idempotent_and_guards() {
    let (mut oms, cid) = oms(OrderStatus::New);
    oms.request_cancel(&cid, at(1)).expect("first");
    oms.request_cancel(&cid, at(2)).expect("second");
    assert!(oms.is_cancel_requested(&cid));
    let other = ClientOrderId::from_uuid(Uuid::from_u128(1));
    assert_eq!(
        oms.request_cancel(&other, at(2)),
        Err(OrderError::OrderNotFound(other))
    );
    oms.cancel_order(&cid, at(3)).expect("cancel");
    assert!(!oms.is_cancel_requested(&cid));
    assert!(matches!(
        oms.request_cancel(&cid, at(4)),
        Err(OrderError::OrderNotActive { .. })
    ));
}

#[test]
fn cancel_rejected_clears_flag() {
    let (mut oms, cid) = oms(OrderStatus::New);
    oms.request_cancel(&cid, at(1)).expect("request");
    oms.cancel_rejected(&cid).expect("rejected");
    assert!(!oms.is_cancel_requested(&cid));
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::New));
    let other = ClientOrderId::from_uuid(Uuid::from_u128(1));
    assert_eq!(
        oms.cancel_rejected(&other),
        Err(OrderError::OrderNotFound(other))
    );
}

#[test]
fn late_fill_after_cancel_keeps_state_and_dedupes() {
    let (mut oms, cid) = oms(OrderStatus::New);
    oms.request_cancel(&cid, at(1)).expect("request");
    oms.cancel_acked(&cid, at(2)).expect("acked");
    let late = fill("late1", 6);
    assert_eq!(
        oms.process_fill(&late, at(3)),
        Ok(FillOutcome::LateFill {
            state: OrderStatus::Cancelled,
            filled_quantity: Quantity::from_u64(6)
        })
    );
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::Cancelled));
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::from_u64(6)));
    assert_eq!(
        oms.process_fill(&late, at(4)),
        Ok(FillOutcome::Duplicate {
            state: OrderStatus::Cancelled
        })
    );
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::from_u64(6)));
}

#[test]
fn late_fill_after_expiry_is_applied() {
    let (mut oms, cid) = oms(OrderStatus::New);
    oms.expire_order(&cid, at(1)).expect("expire");
    assert!(matches!(
        oms.process_fill(&fill("late1", 2), at(2)),
        Ok(FillOutcome::LateFill {
            state: OrderStatus::Expired,
            ..
        })
    ));
}

#[test]
fn late_fill_over_target_is_rejected() {
    let (mut oms, cid) = oms(OrderStatus::New);
    oms.cancel_order(&cid, at(1)).expect("cancel");
    assert!(matches!(
        oms.process_fill(&fill("late1", 11), at(2)),
        Err(OrderError::FillExceedsTarget { .. })
    ));
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::ZERO));
}

#[test]
fn fill_after_reject_is_not_active() {
    let (mut oms, cid) = oms(OrderStatus::PendingNew);
    oms.reject_order(&cid, at(1)).expect("reject");
    assert!(matches!(
        oms.process_fill(&fill("f1", 1), at(2)),
        Err(OrderError::OrderNotActive {
            status: OrderStatus::Rejected,
            ..
        })
    ));
}
