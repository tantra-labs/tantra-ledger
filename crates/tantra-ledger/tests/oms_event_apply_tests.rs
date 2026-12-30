//! Event-driven OMS entry point (gap 0016 slice B): `OrderStateMachine::apply`.

use chrono::{DateTime, TimeZone, Utc};
use proptest::prelude::*;
use tantra_core::{Exchange, FillReport, InstrumentId, OrderSide, OrderStatus, Price, Quantity};
use tantra_ledger::oms::{
    ClientOrderId, FillOutcome, OrderError, OrderEvent, OrderStateMachine, Transition,
};
use uuid::Uuid;

const TARGET: u64 = 10;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn uuid() -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + 78)
}

fn oms_in(state: OrderStatus, target: u64) -> (OrderStateMachine, ClientOrderId) {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(uuid());
    oms.register_request_ids(
        cid,
        uuid(),
        "OMS-78",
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
        "order-78",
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

fn tr(from: OrderStatus, to: OrderStatus) -> Transition {
    Transition {
        from,
        to,
        fill: None,
        bracket_error: None,
        oco_action: None,
    }
}

#[test]
fn ack_moves_pending_new_to_new_and_is_idempotent() {
    let (mut oms, cid) = oms_in(OrderStatus::PendingNew, TARGET);
    assert_eq!(
        oms.apply(&cid, &OrderEvent::Ack, now()),
        Ok(tr(OrderStatus::PendingNew, OrderStatus::New))
    );
    assert_eq!(
        oms.apply(&cid, &OrderEvent::Ack, now()),
        Ok(tr(OrderStatus::New, OrderStatus::New))
    );
}

#[test]
fn reject_moves_pending_new_to_rejected() {
    let (mut oms, cid) = oms_in(OrderStatus::PendingNew, TARGET);
    assert_eq!(
        oms.apply(&cid, &OrderEvent::Reject, now()),
        Ok(tr(OrderStatus::PendingNew, OrderStatus::Rejected))
    );
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::Rejected));
}

#[test]
fn fill_reports_outcome_and_states() {
    let (mut oms, cid) = oms_in(OrderStatus::New, TARGET);
    let t = oms
        .apply(&cid, &OrderEvent::Fill(Box::new(fill("e1", 4))), now())
        .expect("fill ok");
    assert_eq!(t.from, OrderStatus::New);
    assert_eq!(t.to, OrderStatus::PartiallyFilled);
    assert_eq!(
        t.fill,
        Some(FillOutcome::Applied {
            state: OrderStatus::PartiallyFilled,
            fully_filled: false
        })
    );
    let dup = oms
        .apply(&cid, &OrderEvent::Fill(Box::new(fill("e1", 4))), now())
        .expect("dup ok");
    assert_eq!(dup.from, dup.to);
    assert!(matches!(dup.fill, Some(FillOutcome::Duplicate { .. })));
    let last = oms
        .apply(&cid, &OrderEvent::Fill(Box::new(fill("e2", 6))), now())
        .expect("fill ok");
    assert_eq!(last.to, OrderStatus::Filled);
}

#[test]
fn fill_for_other_order_is_invalid_parameters() {
    let (mut oms, _cid) = oms_in(OrderStatus::New, TARGET);
    let other = ClientOrderId::from_uuid(Uuid::from_u128(1));
    oms.register_request_ids(
        other,
        Uuid::from_u128(1),
        "OMS-79",
        OrderStatus::New,
        Quantity::from_u64(TARGET),
        now(),
    )
    .expect("register other");
    assert_eq!(
        oms.apply(&other, &OrderEvent::Fill(Box::new(fill("e1", 1))), now()),
        Err(OrderError::InvalidParameters)
    );
}

#[test]
fn cancel_requested_leaves_state_then_acked_cancels() {
    let (mut oms, cid) = oms_in(OrderStatus::New, TARGET);
    assert_eq!(
        oms.apply(&cid, &OrderEvent::CancelRequested, now()),
        Ok(tr(OrderStatus::New, OrderStatus::New))
    );
    assert_eq!(
        oms.apply(&cid, &OrderEvent::CancelAcked, now()),
        Ok(tr(OrderStatus::New, OrderStatus::Cancelled))
    );
}

#[test]
fn cancel_rejected_leaves_state() {
    let (mut oms, cid) = oms_in(OrderStatus::New, TARGET);
    oms.apply(&cid, &OrderEvent::CancelRequested, now())
        .expect("cancel requested");
    assert_eq!(
        oms.apply(&cid, &OrderEvent::CancelRejected, now()),
        Ok(tr(OrderStatus::New, OrderStatus::New))
    );
}

#[test]
fn expire_moves_new_to_expired() {
    let (mut oms, cid) = oms_in(OrderStatus::New, TARGET);
    assert_eq!(
        oms.apply(&cid, &OrderEvent::Expire, now()),
        Ok(tr(OrderStatus::New, OrderStatus::Expired))
    );
}

#[test]
fn late_fill_after_cancel_keeps_terminal_state() {
    let (mut oms, cid) = oms_in(OrderStatus::New, TARGET);
    oms.apply(&cid, &OrderEvent::CancelAcked, now())
        .expect("cancelled");
    let t = oms
        .apply(&cid, &OrderEvent::Fill(Box::new(fill("e1", 2))), now())
        .expect("late fill");
    assert_eq!(t.from, OrderStatus::Cancelled);
    assert_eq!(t.to, OrderStatus::Cancelled);
    assert!(matches!(t.fill, Some(FillOutcome::LateFill { .. })));
}

#[test]
fn unknown_order_is_not_found() {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(uuid());
    assert_eq!(
        oms.apply(&cid, &OrderEvent::Ack, now()),
        Err(OrderError::OrderNotFound(cid))
    );
}

#[derive(Debug, Clone)]
enum Op {
    Ack,
    Reject,
    NewFill(u64),
    Replay(usize),
    CancelRequested,
    CancelAcked,
    CancelRejected,
    Expire,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Ack),
        Just(Op::Reject),
        (1u64..5).prop_map(Op::NewFill),
        (0usize..64).prop_map(Op::Replay),
        Just(Op::CancelRequested),
        Just(Op::CancelAcked),
        Just(Op::CancelRejected),
        Just(Op::Expire),
    ]
}

proptest! {
    #[test]
    fn random_event_sequences_preserve_invariants(
        ops in proptest::collection::vec(op_strategy(), 1..30),
    ) {
        let (mut oms, cid) = oms_in(OrderStatus::PendingNew, TARGET);
        let target = Quantity::from_u64(TARGET).value();
        let mut applied: Vec<FillReport> = Vec::new();
        let mut counter = 0u32;
        let mut prev_cum = Quantity::from_u64(0).value();

        for op in ops {
            let before_state = oms.get_state(&cid).expect("state");
            let mut replay_of: Option<FillReport> = None;
            let event = match op {
                Op::Ack => OrderEvent::Ack,
                Op::Reject => OrderEvent::Reject,
                Op::NewFill(q) => {
                    counter += 1;
                    OrderEvent::Fill(Box::new(fill(&format!("exec-{counter}"), q)))
                }
                Op::Replay(i) => {
                    if applied.is_empty() {
                        continue;
                    }
                    let f = applied[i % applied.len()].clone();
                    replay_of = Some(f.clone());
                    OrderEvent::Fill(Box::new(f))
                }
                Op::CancelRequested => OrderEvent::CancelRequested,
                Op::CancelAcked => OrderEvent::CancelAcked,
                Op::CancelRejected => OrderEvent::CancelRejected,
                Op::Expire => OrderEvent::Expire,
            };
            let result = oms.apply(&cid, &event, now());
            let after_state = oms.get_state(&cid).expect("state");
            let cum = oms.get_cumulative_fill(&cid).expect("cum").value();

            prop_assert!(cum <= target, "overfilled: {cum}");
            prop_assert!(cum >= prev_cum, "cumulative fill decreased");

            if let Ok(t) = &result {
                prop_assert_eq!(t.from, before_state);
                prop_assert_eq!(t.to, after_state);
                prop_assert!(
                    t.from == t.to || OrderStateMachine::transition(t.from, t.to).is_ok(),
                    "illegal edge {:?} -> {:?}", t.from, t.to
                );
                match (&event, t.fill) {
                    (OrderEvent::Fill(f), Some(FillOutcome::Applied { .. }))
                    | (OrderEvent::Fill(f), Some(FillOutcome::LateFill { .. })) => {
                        prop_assert!(replay_of.is_none(), "replayed id applied twice");
                        applied.push((**f).clone());
                    }
                    (OrderEvent::Fill(_), Some(FillOutcome::Duplicate { .. })) => {
                        prop_assert_eq!(cum, prev_cum, "duplicate changed cumulative fill");
                    }
                    (OrderEvent::Fill(_), None) => {
                        prop_assert!(false, "fill event without outcome");
                    }
                    (_, fill_outcome) => prop_assert!(fill_outcome.is_none()),
                }
            } else {
                prop_assert_eq!(before_state, after_state, "failed event changed state");
                prop_assert_eq!(cum, prev_cum, "failed event changed fill");
            }

            if matches!(before_state, OrderStatus::Filled | OrderStatus::Rejected) {
                prop_assert_eq!(after_state, before_state);
            }
            if matches!(before_state, OrderStatus::Cancelled | OrderStatus::Expired) {
                prop_assert_eq!(after_state, before_state);
            }
            prev_cum = cum;
        }
    }
}
