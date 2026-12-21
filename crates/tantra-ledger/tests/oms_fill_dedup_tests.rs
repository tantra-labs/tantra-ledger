//! Fill dedupe by exec id (gap 0017): `process_fill` is idempotent by
//! `(client_order_id, fill_id)` and aggregates VWAP, fees and commission.

use chrono::{DateTime, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_core::{
    Currency, Exchange, FeeBreakdown, FillReport, InstrumentId, Money, OrderSide, OrderStatus,
    Price, Quantity,
};
use tantra_ledger::oms::{ClientOrderId, FillOutcome, OrderError, OrderStateMachine};
use uuid::Uuid;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn uuid() -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + 77)
}

fn oms_with_target(target: u64) -> (OrderStateMachine, ClientOrderId) {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(uuid());
    oms.register_request_ids(
        cid,
        uuid(),
        "OMS-77",
        OrderStatus::New,
        Quantity::from_u64(target),
        now(),
    )
    .expect("register ok");
    (oms, cid)
}

fn fill(id: &str, price: &str, qty: u64) -> FillReport {
    FillReport::new(
        id,
        "order-77",
        uuid(),
        InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        OrderSide::Buy,
        Price::from_rupees(price).unwrap(),
        Quantity::from_u64(qty),
        "ALGO",
        now(),
        "acct-1",
    )
}

#[test]
fn replayed_partial_fill_is_duplicate() {
    let (mut oms, cid) = oms_with_target(100);
    let f40 = fill("e1", "100", 40);
    assert!(matches!(
        oms.process_fill(&f40, now()),
        Ok(FillOutcome::Applied {
            state: OrderStatus::PartiallyFilled,
            fully_filled: false
        })
    ));
    assert_eq!(
        oms.process_fill(&f40, now()),
        Ok(FillOutcome::Duplicate {
            state: OrderStatus::PartiallyFilled
        })
    );
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::from_u64(40)));
    assert!(matches!(
        oms.process_fill(&fill("e2", "100", 60), now()),
        Ok(FillOutcome::Applied {
            state: OrderStatus::Filled,
            fully_filled: true
        })
    ));
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::from_u64(100)));
}

#[test]
fn replayed_final_fill_is_duplicate_not_inactive() {
    let (mut oms, _) = oms_with_target(10);
    let f = fill("e1", "100", 10);
    oms.process_fill(&f, now()).expect("applied");
    assert_eq!(
        oms.process_fill(&f, now()),
        Ok(FillOutcome::Duplicate {
            state: OrderStatus::Filled
        })
    );
    assert!(matches!(
        oms.process_fill(&fill("e2", "100", 1), now()),
        Err(OrderError::OrderNotActive { .. })
    ));
}

#[test]
fn vwap_is_exact() {
    let (mut oms, cid) = oms_with_target(100);
    oms.process_fill(&fill("e1", "100", 40), now()).unwrap();
    oms.process_fill(&fill("e2", "110", 60), now()).unwrap();
    let entry = oms.entry(&cid).expect("entry");
    assert_eq!(
        entry.avg_fill_price().map(|p| p.value()),
        Some(Decimal::from(106))
    );
}

#[test]
fn fees_and_commission_aggregate() {
    let (mut oms, cid) = oms_with_target(100);
    let mut b1 = FeeBreakdown::zero(Currency::Inr);
    b1.brokerage = Money::inr(Decimal::from(2));
    b1.stt = Money::inr(Decimal::from(3));
    let mut b2 = FeeBreakdown::zero(Currency::Inr);
    b2.brokerage = Money::inr(Decimal::from(3));
    b2.stt = Money::inr(Decimal::from(4));
    let f1 = fill("e1", "100", 40).with_fee_breakdown(b1).unwrap();
    let f2 = fill("e2", "100", 60).with_fee_breakdown(b2).unwrap();
    oms.process_fill(&f1, now()).unwrap();
    oms.process_fill(&f2, now()).unwrap();
    oms.process_fill(&f2, now()).unwrap(); // duplicate: no double count
    let snap = oms.snapshot();
    assert_eq!(snap.total_fees.amount(), Decimal::from(12));
    assert_eq!(snap.total_commission.amount(), Decimal::from(5));
    assert_eq!(oms.entry(&cid).unwrap().exec_ids().len(), 2);
}

#[test]
fn empty_fill_id_is_invalid() {
    let (mut oms, _) = oms_with_target(10);
    assert_eq!(
        oms.process_fill(&fill("  ", "100", 1), now()),
        Err(OrderError::InvalidParameters)
    );
}

proptest! {
    #[test]
    fn duplicates_never_change_total(
        qtys in proptest::collection::vec(1u64..20, 1..12),
        dups in proptest::collection::vec(0usize..12, 0..24),
    ) {
        let total: u64 = qtys.iter().sum();
        let (mut oms, cid) = oms_with_target(total);
        let fills: Vec<FillReport> = qtys
            .iter()
            .enumerate()
            .map(|(i, q)| fill(&format!("e{i}"), "100", *q))
            .collect();
        let mut applied = 0u64;
        for (i, f) in fills.iter().enumerate() {
            let out = oms.process_fill(f, now());
            prop_assert!(matches!(out, Ok(FillOutcome::Applied { .. })), "applied");
            applied += qtys[i];
            for d in dups.iter().filter(|d| **d <= i) {
                let out = oms.process_fill(&fills[*d % fills.len()], now());
                prop_assert!(matches!(out, Ok(FillOutcome::Duplicate { .. })), "dup");
            }
            prop_assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::from_u64(applied)));
            prop_assert!(applied <= total);
        }
        prop_assert_eq!(oms.get_state(&cid), Some(OrderStatus::Filled));
    }
}

#[test]
fn rejected_overshoot_leaves_entry_untouched() {
    let (mut oms, cid) = oms_with_target(100);
    oms.process_fill(&fill("e1", "100", 40), now())
        .expect("first fill applies");
    let before = oms.entry(&cid).expect("entry").clone();
    assert!(matches!(
        oms.process_fill(&fill("e2", "105", 61), now()),
        Err(OrderError::FillExceedsTarget { .. })
    ));
    assert_eq!(oms.entry(&cid).expect("entry"), &before);
}

/// A wall clock stepping backwards must not produce a snapshot that the
/// validating restore then refuses (`updated_at >= created_at`).
#[test]
fn backwards_clock_keeps_snapshot_restorable() {
    let (mut oms, cid) = oms_with_target(100);
    let earlier = now() - chrono::Duration::seconds(5);
    oms.process_fill(&fill("e1", "100", 40), earlier)
        .expect("fill applied");
    assert_eq!(oms.entry(&cid).unwrap().updated_at(), now());
    oms.cancel_order(&cid, earlier).expect("cancel applied");
    let restored = OrderStateMachine::restore(oms.to_snapshot()).expect("restorable");
    assert_eq!(restored.entry(&cid), oms.entry(&cid));
}

/// Fees that would drive the cumulative total negative are rejected
/// all-or-nothing, matching the invariant checked on restore.
#[test]
fn negative_cumulative_fee_is_rejected_without_mutation() {
    let (mut oms, cid) = oms_with_target(100);
    let mut f = fill("e1", "100", 40);
    f.fee = Money::inr(Decimal::from(-1));
    assert!(matches!(
        oms.process_fill(&f, now()),
        Err(OrderError::FillAccounting { .. })
    ));
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::ZERO));
    OrderStateMachine::restore(oms.to_snapshot()).expect("restorable");
}
