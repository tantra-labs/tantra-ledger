//! Bounded OMS state (gap 0022): incremental counters, terminal archival and
//! the idempotency window; plus lot compaction.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_core::{
    AccountId, Currency, Exchange, FillReport, InstrumentId, Money, OrderSide, OrderStatus,
    PositionSide, Price, Quantity,
};
use tantra_ledger::oms::{ClientOrderId, OrderEvent, OrderStateMachine, TransitionError};
use tantra_ledger::portfolio::{AccountState, LotFill, TaxLot};
use uuid::Uuid;

const N: usize = 4;

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

fn uuid(i: usize) -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + i as u128)
}

fn cid(i: usize) -> ClientOrderId {
    ClientOrderId::from_uuid(uuid(i))
}

fn register(
    oms: &mut OrderStateMachine,
    i: usize,
    at: DateTime<Utc>,
) -> Result<(), TransitionError> {
    oms.register_request_ids(
        cid(i),
        uuid(i),
        format!("OMS-{i}"),
        OrderStatus::PendingNew,
        Quantity::from_u64(10),
        at,
    )
}

fn fill(i: usize, id: &str, qty: u64, fee: i64) -> FillReport {
    let mut f = FillReport::new(
        id,
        format!("order-{i}"),
        uuid(i),
        InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        OrderSide::Buy,
        Price::from_rupees("100").unwrap(),
        Quantity::from_u64(qty),
        "ALGO",
        t0(),
        "acct-1",
    );
    f.fee = Money::inr(Decimal::from(fee));
    f
}

#[derive(Debug, Clone)]
enum Op {
    Register(usize),
    Ack(usize),
    Fill(usize, u8, u64, i64),
    CancelReq(usize),
    CancelAck(usize),
    Reject(usize),
    Expire(usize),
    Archive(i64),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..N).prop_map(Op::Register),
        (0..N).prop_map(Op::Ack),
        (0..N, 0u8..4, 1u64..8, 0i64..50).prop_map(|(i, f, q, fee)| Op::Fill(i, f, q, fee)),
        (0..N).prop_map(Op::CancelReq),
        (0..N).prop_map(Op::CancelAck),
        (0..N).prop_map(Op::Reject),
        (0..N).prop_map(Op::Expire),
        (0i64..60).prop_map(Op::Archive),
    ]
}

proptest! {
    #[test]
    fn incremental_counters_equal_recomputed(ops in prop::collection::vec(op(), 0..60)) {
        let mut oms = OrderStateMachine::new();
        for (step, o) in ops.iter().enumerate() {
            let at = t0() + Duration::seconds(step as i64);
            match o {
                Op::Register(i) => { let _ = register(&mut oms, *i, at); }
                Op::Ack(i) => { let _ = oms.apply(&cid(*i), &OrderEvent::Ack, at); }
                Op::Fill(i, f, q, fee) => {
                    let r = fill(*i, &format!("f{i}-{f}"), *q, *fee);
                    let _ = oms.apply(&cid(*i), &OrderEvent::Fill(Box::new(r)), at);
                }
                Op::CancelReq(i) => { let _ = oms.apply(&cid(*i), &OrderEvent::CancelRequested, at); }
                Op::CancelAck(i) => { let _ = oms.apply(&cid(*i), &OrderEvent::CancelAcked, at); }
                Op::Reject(i) => { let _ = oms.apply(&cid(*i), &OrderEvent::Reject, at); }
                Op::Expire(i) => { let _ = oms.apply(&cid(*i), &OrderEvent::Expire, at); }
                Op::Archive(s) => { let _ = oms.archive_terminal(t0() + Duration::seconds(*s)); }
            }
            prop_assert_eq!(oms.snapshot(), oms.recompute_snapshot());
        }
    }
}

#[test]
fn archive_returns_only_old_terminal_orders() {
    let mut oms = OrderStateMachine::new();
    register(&mut oms, 0, t0()).unwrap();
    register(&mut oms, 1, t0()).unwrap();
    register(&mut oms, 2, t0()).unwrap();
    oms.reject_order(&cid(0), t0() + Duration::seconds(1))
        .unwrap();
    oms.reject_order(&cid(1), t0() + Duration::seconds(100))
        .unwrap();
    let out = oms.archive_terminal(t0() + Duration::seconds(50));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].client_order_id(), cid(0));
    assert_eq!(oms.all_order_ids().len(), 2);
    assert_eq!(oms.snapshot().total_orders, 2);
    let restored = OrderStateMachine::restore(oms.to_snapshot()).unwrap();
    assert_eq!(restored.snapshot(), oms.snapshot());
}

#[test]
fn idempotency_holds_in_window_and_is_released_beyond_it() {
    let mut oms = OrderStateMachine::new().with_idempotency_window(2);
    for i in 0..3 {
        register(&mut oms, i, t0()).unwrap();
        oms.reject_order(&cid(i), t0()).unwrap();
    }
    let out = oms.archive_terminal(t0() + Duration::seconds(1));
    assert_eq!(out.len(), 3);
    assert!(oms.all_order_ids().is_empty());
    // Window keeps the two most recent evictions (ids 1, 2); id 0 is forgotten.
    for i in [1, 2] {
        assert!(matches!(
            register(&mut oms, i, t0()),
            Err(TransitionError::DuplicateClientOrderId { .. })
        ));
        assert!(oms.check_idempotency(&cid(i)).is_err());
    }
    assert!(register(&mut oms, 0, t0()).is_ok());
}

fn lot(id: &str, qty: u64) -> TaxLot {
    TaxLot {
        lot_id: id.into(),
        account_id: AccountId::new("acct1"),
        instrument: InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        side: PositionSide::Long,
        entry_price: Price::from_rupees("100").unwrap(),
        quantity: Quantity::from_u64(qty),
        remaining_quantity: Quantity::from_u64(qty),
        entry_date: NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
        created_at: t0(),
        cost_basis: tantra_core::Money::notional(
            Price::from_rupees("100").unwrap(),
            Quantity::from_u64(qty),
            tantra_core::Currency::Inr,
        ),
    }
}

fn sell(qty: u64) -> LotFill {
    LotFill {
        instrument: InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        side: OrderSide::Sell,
        price: Price::from_rupees("110").unwrap(),
        quantity: Quantity::from_u64(qty),
        timestamp: t0(),
    }
}

#[test]
fn compact_exhausted_lots_preserves_matching() {
    let mut a = AccountState::new(Currency::Inr, vec![]);
    for (id, q) in [("L1", 5), ("L2", 5), ("L3", 10)] {
        a.lots.push(lot(id, q));
    }
    a.match_lots(&sell(10)); // exhausts L1, L2
    let mut b = a.clone();
    assert_eq!(b.compact_exhausted_lots(), 2);
    assert_eq!(b.lots.len(), 1);
    assert_eq!(b.positions, a.positions);
    assert_eq!(b.compact_exhausted_lots(), 0);
    let ma = a.match_lots_with_remainder(&sell(15));
    let mb = b.match_lots_with_remainder(&sell(15));
    assert_eq!(ma.matched, mb.matched);
    assert_eq!(ma.unmatched_quantity, mb.unmatched_quantity);
    assert_eq!(a.positions, b.positions);
}
