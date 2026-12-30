//! Gap 0016(a) provider side: validated `OrderEntry::restore` constructor.

use chrono::{DateTime, Duration, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::collections::BTreeSet;
use tantra_core::{ClientOrderId, Money, OrderStatus, Price, Quantity};
use tantra_ledger::oms::{
    OrderEntry, OrderEntryParts, OrderLogError, OrderStateMachine, TransitionError,
};
use uuid::Uuid;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn parts(state: OrderStatus, target: u64, filled: u64) -> OrderEntryParts {
    let uuid = Uuid::from_u128(7);
    OrderEntryParts {
        client_order_id: ClientOrderId::from_uuid(uuid),
        client_order_uuid: uuid,
        order_id: "order-7".to_string(),
        state,
        target_quantity: Quantity::from_u64(target),
        filled_quantity: Quantity::from_u64(filled),
        created_at: t0(),
        updated_at: t0() + Duration::seconds(1),
        avg_fill_price: (filled > 0).then(|| Price::from_rupees("100.5").unwrap()),
        total_fees: Money::zero_inr(),
        total_commission: Money::zero_inr(),
        exec_ids: BTreeSet::new(),
        spec: None,
    }
}

fn invalid(p: OrderEntryParts) -> bool {
    matches!(OrderEntry::restore(p), Err(OrderLogError::Invalid(_)))
}

#[test]
fn valid_parts_round_trip_through_accessors() {
    let e = OrderEntry::restore(parts(OrderStatus::PartiallyFilled, 10, 4)).unwrap();
    assert_eq!(e.state(), OrderStatus::PartiallyFilled);
    assert_eq!(e.filled_quantity(), Quantity::from_u64(4));
    assert_eq!(e.target_quantity(), Quantity::from_u64(10));
}

#[test]
fn rejects_overfill() {
    assert!(invalid(parts(OrderStatus::PartiallyFilled, 10, 11)));
}

#[test]
fn rejects_zero_target() {
    assert!(invalid(parts(OrderStatus::New, 0, 0)));
}

#[test]
fn rejects_filled_state_without_full_quantity() {
    assert!(invalid(parts(OrderStatus::Filled, 10, 4)));
}

#[test]
fn rejects_partial_state_with_zero_or_full_quantity() {
    assert!(invalid(parts(OrderStatus::PartiallyFilled, 10, 0)));
    assert!(invalid(parts(OrderStatus::PartiallyFilled, 10, 10)));
}

#[test]
fn rejects_unfilled_states_carrying_fills() {
    assert!(invalid(parts(OrderStatus::PendingNew, 10, 1)));
    assert!(invalid(parts(OrderStatus::New, 10, 1)));
}

#[test]
fn rejects_fills_without_average_price_and_vice_versa() {
    let mut p = parts(OrderStatus::PartiallyFilled, 10, 4);
    p.avg_fill_price = None;
    assert!(invalid(p));
    let mut p = parts(OrderStatus::New, 10, 0);
    p.avg_fill_price = Some(Price::from_rupees("1").unwrap());
    assert!(invalid(p));
}

#[test]
fn rejects_updated_before_created() {
    let mut p = parts(OrderStatus::New, 10, 0);
    p.updated_at = p.created_at - Duration::seconds(1);
    assert!(invalid(p));
}

#[test]
fn rejects_negative_costs() {
    let mut p = parts(OrderStatus::New, 10, 0);
    p.total_fees = Money::inr(Decimal::NEGATIVE_ONE);
    assert!(invalid(p));
    let mut p = parts(OrderStatus::New, 10, 0);
    p.total_commission = Money::inr(Decimal::NEGATIVE_ONE);
    assert!(invalid(p));
}

#[test]
fn rejects_exec_ids_beyond_bound() {
    let mut p = parts(OrderStatus::New, 10, 0);
    p.exec_ids = (0..=tantra_ledger::oms::MAX_FILLS_PER_ORDER)
        .map(|i| format!("x{i}"))
        .collect();
    assert!(invalid(p));
}

proptest! {
    #[test]
    fn restore_accepts_exactly_consistent_state_quantity_pairs(
        target in 0u64..50, filled in 0u64..60, s in 0usize..7,
    ) {
        let state = [
            OrderStatus::PendingNew, OrderStatus::New, OrderStatus::PartiallyFilled,
            OrderStatus::Filled, OrderStatus::Cancelled, OrderStatus::Rejected,
            OrderStatus::Expired,
        ][s];
        let consistent = target > 0 && filled <= target && match state {
            OrderStatus::PendingNew | OrderStatus::New => filled == 0,
            OrderStatus::PartiallyFilled => filled > 0 && filled < target,
            OrderStatus::Filled => filled == target,
            _ => true,
        };
        let got = OrderEntry::restore(parts(state, target, filled));
        prop_assert_eq!(got.is_ok(), consistent);
    }
}

fn register_rejects(state: OrderStatus, target: u64) {
    let mut oms = OrderStateMachine::new();
    let entry = OrderEntry::new(
        ClientOrderId::from_uuid(Uuid::from_u128(7)),
        Uuid::from_u128(7),
        "order-7",
        state,
        Quantity::from_u64(target),
        t0(),
    );
    let id = entry.client_order_id();
    assert!(matches!(
        oms.register_order(entry),
        Err(TransitionError::InvalidEntry { .. })
    ));
    assert!(oms.entry(&id).is_none());
}

#[test]
fn register_order_rejects_filled_entry_with_zero_fill() {
    register_rejects(OrderStatus::Filled, 10);
}

#[test]
fn register_order_rejects_partially_filled_entry_with_zero_fill() {
    register_rejects(OrderStatus::PartiallyFilled, 10);
}

#[test]
fn overfilled_entry_json_fails_to_deserialize() {
    let e = OrderEntry::restore(parts(OrderStatus::PartiallyFilled, 10, 4)).unwrap();
    let mut v = serde_json::to_value(&e).unwrap();
    v["filled_quantity"] = serde_json::to_value(Quantity::from_u64(11)).unwrap();
    assert!(serde_json::from_value::<OrderEntry>(v).is_err());
}

#[test]
fn valid_entry_json_round_trips() {
    let e = OrderEntry::restore(parts(OrderStatus::PartiallyFilled, 10, 4)).unwrap();
    let back: OrderEntry =
        serde_json::from_value(serde_json::to_value(&e).unwrap()).expect("round trip");
    assert_eq!(back, e);
}
