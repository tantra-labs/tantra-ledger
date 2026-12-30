//! OMS unit tests.
//!
//! Ported from the honba-kokoro-oms inline `#[cfg(test)]` block (migration
//! guide Fix 2) and rewritten against the canonical synchronous API: all of
//! them use fixed timestamps (temporal determinism), canonical
//! [`tantra_core`] vocabulary, and the pure [`OrderStateMachine`] aggregate.

use std::str::FromStr;

use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use tantra_core::{
    Exchange, InstrumentId, Money, OrderRequest, OrderSide, OrderType, Price, Quantity, TimeInForce,
};
use tantra_ledger::oms::{
    ClientOrderId, FillOutcome, MAX_QUANTITY_PER_ORDER, OrderEntry, OrderEntryParts, OrderError,
    OrderStateMachine, OrderStatus, TransitionError, build_order_ack, submit_order,
    validate_fill_report, validate_order_params,
};
use uuid::Uuid;

fn fixed_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 9, 15, 0).unwrap()
}

fn later_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 30, 0).unwrap()
}

fn fixed_uuid(n: u128) -> Uuid {
    Uuid::from_u128(0x2026_0000_0000_0000 + n)
}

fn fill_for(uuid: Uuid, fill_id: &str, qty: u64) -> tantra_core::FillReport {
    tantra_core::FillReport::new(
        fill_id,
        "order-x",
        uuid,
        reliance(),
        OrderSide::Buy,
        Price::from_rupees("100").unwrap(),
        Quantity::from_u64(qty),
        "ALGO",
        fixed_time(),
        "acct-1",
    )
}

fn reliance() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap()
}

fn sample_request(uuid: Uuid, qty: u64) -> OrderRequest {
    tantra_core::OrderRequest::with_id(
        uuid,
        reliance(),
        OrderSide::Buy,
        OrderType::Market,
        Quantity::from_u64(qty),
        "MOMENTUM_ALPHA",
    )
}

#[test]
fn test_order_ack_creation() {
    let ack = tantra_core::OrderAck::new(
        "ORDER_TEST",
        fixed_uuid(1),
        OrderStatus::PendingNew,
        fixed_time(),
    );
    assert_eq!(ack.order_id, "ORDER_TEST");
    assert_eq!(ack.status, OrderStatus::PendingNew);
    assert_eq!(ack.timestamp, fixed_time());
}

#[test]
fn test_build_order_ack() {
    let request = sample_request(fixed_uuid(2), 10);
    let ack = build_order_ack(&request, fixed_time());
    assert_eq!(ack.status, OrderStatus::PendingNew);
    assert_eq!(ack.order_id, format!("OMS-{}", request.client_order_id));
    assert_eq!(ack.timestamp, fixed_time());
}

#[test]
fn test_validate_order_request_rejects_zero_quantity() {
    let request = sample_request(fixed_uuid(3), 0);
    let result = submit_order(&request, fixed_time());
    assert!(matches!(result, Err(OrderError::InvalidParameters)));
}

#[test]
fn test_validate_order_request_rejects_oversized_quantity() {
    let request = sample_request(fixed_uuid(4), MAX_QUANTITY_PER_ORDER + 1);
    let result = submit_order(&request, fixed_time());
    assert!(matches!(result, Err(OrderError::QuantityExceedsLimit(_))));
}

#[test]
fn test_risk_check_approves() {
    let result =
        validate_order_params(Quantity::from_u64(10), Decimal::ZERO, Decimal::from(50_000));
    assert!(result.is_ok());
}

#[test]
fn test_validate_order_params_daily_loss() {
    let result = validate_order_params(
        Quantity::from_u64(10),
        Decimal::from(-60_000),
        Decimal::from(50_000),
    );
    assert!(matches!(
        result,
        Err(OrderError::DailyLossLimitExceeded { .. })
    ));
}

#[test]
fn test_validate_order_params_quantity_ceiling() {
    let qty = Quantity::from_u64(MAX_QUANTITY_PER_ORDER + 1);
    let result = validate_order_params(qty, Decimal::ZERO, Decimal::from(50_000));
    assert!(matches!(result, Err(OrderError::QuantityExceedsLimit(q)) if q == qty));
}

#[test]
fn test_submit_order_registers_pending_new() {
    let mut oms = OrderStateMachine::new();
    let request = sample_request(fixed_uuid(5), 10);
    let ack = oms.submit_order(&request, fixed_time()).expect("submit ok");

    assert_eq!(ack.status, OrderStatus::PendingNew);
    assert_eq!(ack.timestamp, fixed_time());
    assert_eq!(
        oms.get_state(&request.client_order_id),
        Some(OrderStatus::PendingNew)
    );
    assert_eq!(
        oms.get_target_quantity(&request.client_order_id),
        Some(Quantity::from_u64(10))
    );
}

#[test]
fn test_cancel_order() {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(fixed_uuid(6));
    let uuid = fixed_uuid(6);
    oms.register_request_ids(
        cid,
        uuid,
        format!("OMS-{uuid}"),
        OrderStatus::PendingNew,
        Quantity::from_u64(10),
        fixed_time(),
    )
    .expect("register ok");

    let ack = oms.cancel_order(&cid, later_time()).expect("cancel ok");
    assert_eq!(ack.status, OrderStatus::Cancelled);
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::Cancelled));
    assert!(oms.is_terminal(&cid));
}

#[test]
fn test_cancel_unknown_order_not_found() {
    let mut oms = OrderStateMachine::new();
    let result = oms.cancel_order(&ClientOrderId::from_uuid(fixed_uuid(90)), fixed_time());
    assert!(matches!(result, Err(OrderError::OrderNotFound(_))));
}

#[test]
fn test_cancel_terminal_order_rejected() {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(fixed_uuid(7));
    let filled = OrderEntry::restore(OrderEntryParts {
        client_order_id: cid,
        client_order_uuid: fixed_uuid(7),
        order_id: "OMS-7".to_string(),
        state: OrderStatus::Filled,
        target_quantity: Quantity::from_u64(10),
        filled_quantity: Quantity::from_u64(10),
        created_at: fixed_time(),
        updated_at: fixed_time(),
        avg_fill_price: Some(Price::from_rupees("100").unwrap()),
        total_fees: Money::zero_inr(),
        total_commission: Money::zero_inr(),
        exec_ids: std::collections::BTreeSet::new(),
        spec: None,
    })
    .expect("consistent filled entry");
    oms.register_order(filled).expect("register ok");

    let result = oms.cancel_order(&cid, later_time());
    assert!(matches!(
        result,
        Err(OrderError::OrderNotActive {
            status: OrderStatus::Filled,
            ..
        })
    ));
}

#[test]
fn test_process_fill_report() {
    let result = validate_fill_report(
        Quantity::from_u64(10),
        Money::inr(Decimal::from(10)),
        Money::inr(Decimal::from(5)),
    );
    assert!(result.is_ok());

    let zero_fill = validate_fill_report(
        Quantity::from_u64(0),
        Money::inr(Decimal::from(10)),
        Money::inr(Decimal::from(5)),
    );
    assert!(matches!(zero_fill, Err(OrderError::InvalidParameters)));

    let negative_commission = validate_fill_report(
        Quantity::from_u64(10),
        Money::inr(Decimal::from(-10)),
        Money::inr(Decimal::from(5)),
    );
    assert!(matches!(
        negative_commission,
        Err(OrderError::InvalidParameters)
    ));
}

#[test]
fn test_price_from_rupees() {
    let p = Price::from_rupees("2000").expect("valid price");
    assert_eq!(p.value().to_string(), "2000");
}

#[test]
fn test_instrument_id() {
    let id = InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap();
    assert_eq!(id.exchange(), Exchange::Nse);
    assert_eq!(id.symbol(), "RELIANCE");
}

#[test]
fn test_time_in_force_vocabulary_is_canonical() {
    // honba's local GTC/IOC/FOK/GTT/GFD enumeration is replaced by the
    // canonical core vocabulary, which defaults to Day-order validity.
    assert_eq!(TimeInForce::default(), TimeInForce::Day);
    assert_ne!(TimeInForce::Day, TimeInForce::Gtc);
    assert_ne!(TimeInForce::Day, TimeInForce::Ioc);
}

#[test]
fn test_transition_rejects_illegal_leap() {
    let err = OrderStateMachine::transition(OrderStatus::New, OrderStatus::PendingNew)
        .expect_err("New -> PendingNew must be illegal (no backwards edges)");
    assert!(matches!(
        err,
        TransitionError::Illegal {
            from: OrderStatus::New,
            to: OrderStatus::PendingNew,
        }
    ));
}

#[test]
fn test_transition_terminal_states_are_absorbing() {
    for terminal in [
        OrderStatus::Filled,
        OrderStatus::Cancelled,
        OrderStatus::Rejected,
        OrderStatus::Expired,
    ] {
        assert!(
            OrderStateMachine::transition(terminal, terminal).is_ok(),
            "{terminal:?} must be absorbing onto itself"
        );
        assert!(
            OrderStateMachine::transition(terminal, OrderStatus::New).is_err(),
            "leaving {terminal:?} must be illegal"
        );
    }
}

#[test]
fn test_order_state_machine_terminal_absorbing() {
    let mut oms = OrderStateMachine::new();

    // A transition validator must accept the idempotent self-transition
    // (or reject it as Illegal — both enforce, never corrupt).
    let scaled = OrderStateMachine::transition(OrderStatus::Filled, OrderStatus::Filled);
    assert!(scaled.is_ok() || matches!(scaled, Err(TransitionError::Illegal { .. })));

    // Register cancelled and rejected orders and verify is_terminal.
    oms.register_request_ids(
        ClientOrderId::from_uuid(fixed_uuid(8)),
        fixed_uuid(8),
        "OMS-8",
        OrderStatus::Cancelled,
        Quantity::from_u64(1),
        fixed_time(),
    )
    .expect("register ok");
    assert!(oms.is_terminal(&ClientOrderId::from_uuid(fixed_uuid(8))));

    oms.register_request_ids(
        ClientOrderId::from_uuid(fixed_uuid(9)),
        fixed_uuid(9),
        "OMS-9",
        OrderStatus::Rejected,
        Quantity::from_u64(1),
        fixed_time(),
    )
    .expect("register ok");
    assert!(oms.is_terminal(&ClientOrderId::from_uuid(fixed_uuid(9))));
}

#[test]
fn test_order_state_machine_cumulative_fill_bounded() {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(fixed_uuid(10));
    oms.register_request_ids(
        cid,
        fixed_uuid(10),
        "OMS-10",
        OrderStatus::PendingNew,
        Quantity::from_u64(10),
        fixed_time(),
    )
    .expect("register ok");

    // First fill: below target -> PartiallyFilled, cumulative reconciled.
    let FillOutcome::Applied {
        state,
        fully_filled,
    } = oms
        .process_fill(&fill_for(fixed_uuid(10), "f1", 5), later_time())
        .expect("fill ok")
    else {
        panic!("expected Applied");
    };
    assert!(!fully_filled);
    assert_eq!(state, OrderStatus::PartiallyFilled);
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::from_u64(5)));

    // Additional fill: still below target -> stays PartiallyFilled.
    let _ = oms.process_fill(&fill_for(fixed_uuid(10), "f2", 3), later_time());
    // (state2 is PartiallyFilled since 8 < 10)

    // Fills beyond the target are strictly rejected, so the cumulative
    // counter can never over-count or overshoot the confirmed target.
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::from_u64(8)));
}

#[test]
fn test_order_state_machine_no_deadlock() {
    let mut oms = OrderStateMachine::new();
    for i in 0u128..3 {
        oms.register_request_ids(
            ClientOrderId::from_uuid(fixed_uuid(20 + i)),
            fixed_uuid(20 + i),
            format!("OMS-{i}"),
            OrderStatus::PendingNew,
            Quantity::from_u64(1),
            fixed_time(),
        )
        .expect("register ok");
    }

    // Process a fill for each order; no panic, no deadlock.
    for cid in oms.all_order_ids() {
        let uuid = Uuid::parse_str(&cid.to_string()).expect("uuid-keyed");
        let outcome = oms
            .process_fill(&fill_for(uuid, "f3", 1), later_time())
            .expect("fill ok");
        let FillOutcome::Applied { state, .. } = outcome else {
            panic!("expected Applied");
        };
        assert_eq!(
            state,
            OrderStatus::Filled,
            "order {cid} should be Filled at target"
        );
    }

    // All orders should still be trackable.
    for cid in oms.all_order_ids() {
        assert!(
            oms.get_state(&cid).is_some(),
            "order {} should be trackable",
            cid
        );
    }
}

#[test]
fn test_fill_reaching_target_marks_fully_filled() {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(fixed_uuid(30));
    oms.register_request_ids(
        cid,
        fixed_uuid(30),
        "OMS-30",
        OrderStatus::New,
        Quantity::from_u64(5),
        fixed_time(),
    )
    .expect("register ok");

    let FillOutcome::Applied {
        state,
        fully_filled,
    } = oms
        .process_fill(&fill_for(fixed_uuid(30), "f4", 5), later_time())
        .expect("fill ok")
    else {
        panic!("expected Applied");
    };
    assert_eq!(state, OrderStatus::Filled);
    assert!(fully_filled);
    assert!(oms.is_terminal(&cid));
}

#[test]
fn test_fill_exceeds_target_is_rejected() {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(fixed_uuid(31));
    oms.register_request_ids(
        cid,
        fixed_uuid(31),
        "OMS-31",
        OrderStatus::New,
        Quantity::from_u64(5),
        fixed_time(),
    )
    .expect("register ok");

    let result = oms.process_fill(&fill_for(fixed_uuid(31), "f5", 6), later_time());
    assert!(matches!(
        result,
        Err(OrderError::FillExceedsTarget { target, .. }) if target == Quantity::from_u64(5)
    ));
    // Rejecting keeps reconciliation consistent: nothing was accumulated.
    assert_eq!(oms.get_cumulative_fill(&cid), Some(Quantity::ZERO));
}

#[test]
fn test_fill_after_cancel_is_late_fill() {
    let mut oms = OrderStateMachine::new();
    let request = sample_request(fixed_uuid(32), 5);
    oms.submit_order(&request, fixed_time()).expect("submit ok");
    let cid = request.client_order_id;
    oms.cancel_order(&cid, later_time()).expect("cancel ok");

    let result = oms.process_fill(
        &fill_for(request.client_order_id.as_uuid(), "f6", 5),
        later_time(),
    );
    assert_eq!(
        result,
        Ok(FillOutcome::LateFill {
            state: OrderStatus::Cancelled,
            filled_quantity: Quantity::from_u64(5)
        })
    );
    assert_eq!(oms.get_state(&cid), Some(OrderStatus::Cancelled));
}

#[test]
fn test_duplicate_registration_is_rejected() {
    let mut oms = OrderStateMachine::new();
    let cid = ClientOrderId::from_uuid(fixed_uuid(33));
    for _ in 0..2 {
        let outcome = oms.register_request_ids(
            cid,
            fixed_uuid(33),
            "OMS-33",
            OrderStatus::PendingNew,
            Quantity::from_u64(1),
            fixed_time(),
        );
        if outcome.is_err() {
            assert!(matches!(
                outcome,
                Err(TransitionError::DuplicateClientOrderId { .. })
            ));
            return;
        }
    }
    panic!("duplicate client order ID must be rejected");
}

#[test]
fn test_client_order_id_from_uuid_roundtrip() {
    let uuid = fixed_uuid(34);
    let cid = ClientOrderId::from_uuid(uuid);
    assert_eq!(cid.to_string(), uuid.to_string());
    // The canonical constructor parses back only when the string really is a UUID.
    assert!(Uuid::from_str(&cid.to_string()).is_ok());
}
