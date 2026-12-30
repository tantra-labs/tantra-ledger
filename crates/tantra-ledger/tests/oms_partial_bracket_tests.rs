//! Partial entry fills on brackets and OMS-owned bracket routing / snapshot
//! (gap 0032 item 3, plan 0008 Phase 1).

use chrono::{DateTime, Duration, TimeZone, Utc};
use tantra_core::{
    Exchange, FillReport, InstrumentId, OrderRequest, OrderSide, OrderType, Price, Quantity,
};
use tantra_ledger::oms::{
    BracketEvent, BracketOrder, ClientOrderId, OrderBookSnapshot, OrderError, OrderEvent,
    OrderStateMachine, ReplaceDelta,
};
use tantra_research::PlannedTarget;
use uuid::Uuid;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn uuid() -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + 555)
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

fn request(q: u64) -> OrderRequest {
    OrderRequest::with_id(
        uuid(),
        instrument(),
        OrderSide::Buy,
        OrderType::Limit(px("1000")),
        qty(q),
        "ALGO",
    )
}

fn target(price: &str, q: u64) -> PlannedTarget {
    PlannedTarget {
        price: px(price),
        qty: qty(q),
        reason: "t".to_string(),
    }
}

fn bracket(entry_qty: u64, targets: Vec<PlannedTarget>) -> BracketOrder {
    BracketOrder::new(request(entry_qty), px("950"), targets, None).unwrap()
}

fn fill(id: &str, price: &str, q: u64) -> FillReport {
    FillReport::new(
        id,
        "order-555",
        uuid(),
        instrument(),
        OrderSide::Buy,
        px(price),
        qty(q),
        "ALGO",
        t0(),
        "acct-1",
    )
}

fn target_qtys(b: &BracketOrder) -> Vec<Quantity> {
    b.remaining_targets.iter().map(|t| t.qty).collect()
}

fn three_targets() -> Vec<PlannedTarget> {
    vec![
        target("1100", 100),
        target("1150", 100),
        target("1200", 100),
    ]
}

#[test]
fn two_partial_fills_arm_stop_and_targets_proportionally() {
    let mut b = bracket(300, three_targets());
    b.on_entry_fill(&fill("a", "1000", 100), t0()).unwrap();
    assert_eq!(b.open_qty(), qty(100));
    assert_eq!(b.resting_stop_qty(), qty(100));
    assert_eq!(target_qtys(&b), vec![qty(33), qty(33), qty(34)]);
    assert_eq!(b.entry_fill.as_ref().unwrap().price, px("1000"));

    b.on_entry_fill(&fill("b", "1003", 200), t0() + Duration::seconds(1))
        .unwrap();
    assert_eq!(b.open_qty(), qty(300));
    assert_eq!(b.resting_stop_qty(), qty(300));
    assert_eq!(target_qtys(&b), vec![qty(100), qty(100), qty(100)]);
    let agg = b.entry_fill.as_ref().unwrap();
    assert_eq!(agg.quantity, qty(300));
    assert_eq!(agg.price, px("1002"));
    let fills = b
        .events()
        .iter()
        .filter(|e| matches!(e, BracketEvent::EntryFilled { .. }))
        .count();
    assert_eq!(fills, 2);
}

#[test]
fn target_sum_equals_open_qty_when_ladder_covers_entry() {
    let mut b = bracket(
        10,
        vec![target("1100", 3), target("1150", 3), target("1200", 4)],
    );
    b.on_entry_fill(&fill("a", "1000", 7), t0()).unwrap();
    let sum: Quantity =
        Quantity::try_new(b.remaining_targets.iter().map(|t| t.qty.value()).sum()).unwrap();
    assert_eq!(sum, b.open_qty());
}

#[test]
fn duplicate_fill_id_ignored_and_overfill_refused() {
    let mut b = bracket(300, three_targets());
    b.on_entry_fill(&fill("a", "1000", 100), t0()).unwrap();
    b.on_entry_fill(&fill("a", "1000", 100), t0()).unwrap();
    assert_eq!(b.open_qty(), qty(100));
    assert_eq!(b.events().len(), 1);
    let err = b.on_entry_fill(&fill("b", "1000", 201), t0()).unwrap_err();
    assert!(matches!(err, OrderError::InvalidBracket(_)));
    assert_eq!(b.open_qty(), qty(100));
}

fn oms_with_bracket(entry_qty: u64) -> (OrderStateMachine, BracketOrder) {
    let mut oms = OrderStateMachine::new();
    oms.submit_order(&request(entry_qty), t0()).unwrap();
    let b = bracket(entry_qty, three_targets());
    oms.attach_bracket(b.clone()).unwrap();
    (oms, b)
}

#[test]
fn oms_routes_entry_fills_to_attached_bracket() {
    let (mut oms, b) = oms_with_bracket(300);
    let tr = oms
        .apply(
            &cid(),
            &OrderEvent::Fill(Box::new(fill("a", "1000", 100))),
            t0(),
        )
        .unwrap();
    assert!(tr.bracket_error.is_none());
    let live = oms.bracket(&b.bracket_id).unwrap();
    assert_eq!(live.open_qty(), qty(100));
    assert_eq!(oms.snapshot().open_brackets.len(), 1);
    assert_eq!(oms.snapshot().open_brackets[0].open_qty, qty(100));
    assert_eq!(oms.snapshot(), oms.recompute_snapshot());

    // Replay of the same fill: order dedupes, bracket stays untouched.
    oms.apply(
        &cid(),
        &OrderEvent::Fill(Box::new(fill("a", "1000", 100))),
        t0(),
    )
    .unwrap();
    assert_eq!(oms.bracket(&b.bracket_id).unwrap().open_qty(), qty(100));
}

#[test]
fn attach_refuses_unknown_entry_and_duplicates() {
    let mut oms = OrderStateMachine::new();
    let b = bracket(300, three_targets());
    assert!(matches!(
        oms.attach_bracket(b.clone()),
        Err(OrderError::OrderNotFound(_))
    ));
    oms.submit_order(&request(300), t0()).unwrap();
    oms.attach_bracket(b.clone()).unwrap();
    assert!(matches!(
        oms.attach_bracket(b),
        Err(OrderError::InvalidBracket(_))
    ));
}

#[test]
fn bracket_error_does_not_corrupt_order_accounting() {
    // Bracket entry quantity (100) is below the order target (300): the third
    // entry fill overfills the bracket but is legitimate for the order.
    let mut oms = OrderStateMachine::new();
    oms.submit_order(&request(300), t0()).unwrap();
    oms.attach_bracket(bracket(100, three_targets())).unwrap();
    oms.apply(
        &cid(),
        &OrderEvent::Fill(Box::new(fill("a", "1000", 100))),
        t0(),
    )
    .unwrap();
    let tr = oms
        .apply(
            &cid(),
            &OrderEvent::Fill(Box::new(fill("b", "1000", 50))),
            t0(),
        )
        .unwrap();
    assert!(matches!(
        tr.bracket_error,
        Some(OrderError::InvalidBracket(_))
    ));
    assert_eq!(oms.get_cumulative_fill(&cid()), Some(qty(150)));
}

#[test]
fn snapshot_round_trips_brackets_and_pending_modify() {
    let (mut oms, b) = oms_with_bracket(300);
    oms.apply(
        &cid(),
        &OrderEvent::Fill(Box::new(fill("a", "1000", 100))),
        t0(),
    )
    .unwrap();
    let delta = ReplaceDelta {
        new_price: Some(px("1001")),
        ..ReplaceDelta::default()
    };
    oms.request_modify(&cid(), delta.clone()).unwrap();
    let json = serde_json::to_string(&oms.to_snapshot()).unwrap();
    let restored =
        OrderStateMachine::restore(serde_json::from_str::<OrderBookSnapshot>(&json).unwrap())
            .unwrap();
    assert_eq!(restored.bracket(&b.bracket_id), oms.bracket(&b.bracket_id));
    assert_eq!(restored.pending_modify(&cid()), Some(&delta));
    assert_eq!(restored.snapshot().open_brackets.len(), 1);
}
