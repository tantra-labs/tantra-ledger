//! A rejected order must not keep a stale `cancel_requested` flag, otherwise
//! `to_snapshot` -> `restore` fails with "cancel requested for terminal order".

use chrono::{DateTime, TimeZone, Utc};
use tantra_core::{OrderStatus, Quantity};
use tantra_ledger::oms::{ClientOrderId, OrderStateMachine};
use uuid::Uuid;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 10, 0, 0).unwrap()
}

#[test]
fn reject_after_cancel_request_restores_from_snapshot() {
    let mut oms = OrderStateMachine::new();
    let id = Uuid::from_u128(0x2026_0000_0000_0000 + 81);
    let cid = ClientOrderId::from_uuid(id);
    oms.register_request_ids(
        cid,
        id,
        "OMS-81",
        OrderStatus::New,
        Quantity::from_u64(10),
        now(),
    )
    .expect("register ok");
    oms.request_cancel(&cid, now()).expect("cancel request ok");
    oms.reject_order(&cid, now()).expect("reject ok");

    let restored = OrderStateMachine::restore(oms.to_snapshot());
    assert!(restored.is_ok(), "restore failed: {:?}", restored.err());
}
