//! Root gap 0010 step 7: replay the shared golden fill stream through the OMS.

use chrono::{DateTime, Utc};
use serde_json::Value;
use tantra_core::{FillReport, OrderRequest, Price, Quantity};
use tantra_ledger::oms::{FillOutcome, OrderStateMachine};

const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../tantra-core/schema/golden/order_lifecycle_golden.json"
));

#[test]
fn golden_fill_stream_dedupes_and_aggregates() {
    let fx: Value = serde_json::from_str(FIXTURE).unwrap();
    let ts: DateTime<Utc> = fx["ts"].as_str().unwrap().parse().unwrap();
    let req: OrderRequest = serde_json::from_value(fx["order_request"].clone()).unwrap();
    let mut oms = OrderStateMachine::new();
    oms.submit_order(&req, ts).unwrap();

    let (mut applied, mut dup) = (0u64, 0u64);
    for ev in fx["events"].as_array().unwrap() {
        if ev["kind"] != "fill" {
            continue;
        }
        let fill = FillReport::new(
            ev["fill_id"].as_str().unwrap(),
            fx["broker_order_id"].as_str().unwrap(),
            req.client_order_id,
            req.instrument.clone(),
            req.side,
            Price::from_rupees(ev["price"].as_str().unwrap()).unwrap(),
            Quantity::try_new(ev["quantity"].as_str().unwrap().parse().unwrap()).unwrap(),
            req.algo_id.clone(),
            ts,
            "default",
        );
        match oms.process_fill(&fill, ts).unwrap() {
            FillOutcome::Applied { .. } => applied += 1,
            FillOutcome::Duplicate { .. } => dup += 1,
            FillOutcome::LateFill { .. } => {}
        }
    }
    let exp = &fx["expected"];
    assert_eq!(applied, exp["applied_fills"].as_u64().unwrap());
    assert_eq!(dup, exp["duplicate_fills"].as_u64().unwrap());
    let entry = oms.entry(&req.client_order_id).unwrap();
    assert_eq!(
        entry.filled_quantity().value().to_string(),
        exp["filled_quantity"].as_str().unwrap()
    );
    assert_eq!(
        entry
            .avg_fill_price()
            .unwrap()
            .value()
            .normalize()
            .to_string(),
        exp["avg_fill_price"].as_str().unwrap()
    );
    assert_eq!(
        format!("{:?}", entry.state()),
        exp["final_status"].as_str().unwrap()
    );
}
