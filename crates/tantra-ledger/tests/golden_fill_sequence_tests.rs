//! Golden fill-sequence parity vector (root gap 0014 step 6). Mirrored to
//! `tantra-ffi/python/tests/fixtures/golden_fill_sequence.json`; Rust is the reference.

use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use std::str::FromStr;
use tantra_core::Exchange;
use tantra_ledger::portfolio::{
    AccountState, Currency, InstrumentId, OrderSide, PositionSide, Price, Quantity,
};

#[derive(Deserialize)]
struct Fill {
    side: String,
    qty: String,
    price: String,
}

#[derive(Deserialize)]
struct Expected {
    side: String,
    quantity: String,
    avg_price: String,
    realized_pnl: String,
    per_fill_realized: Vec<String>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    fills: Vec<Fill>,
    expected: Expected,
}

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

#[test]
fn golden_fill_sequences_match_fixture() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("fixtures/golden_fill_sequence.json")).unwrap();
    assert!(!cases.is_empty());
    let inst = InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap();
    for case in cases {
        let mut acct = AccountState::new(Currency::Inr, vec![]);
        let mut per_fill = Vec::new();
        for (n, f) in case.fills.iter().enumerate() {
            let side = match f.side.as_str() {
                "BUY" => OrderSide::Buy,
                "SELL" => OrderSide::Sell,
                other => panic!("{}: bad side {other}", case.name),
            };
            let ts = Utc.timestamp_opt(1_700_000_000 + n as i64, 0).unwrap();
            let pnl = acct
                .apply_position_fill(
                    &inst,
                    side,
                    Quantity::from_u64(f.qty.parse().unwrap()),
                    Price::from_rupees(&f.price).unwrap(),
                    ts,
                )
                .unwrap();
            per_fill.push(pnl.amount());
        }
        let pos = &acct.positions[0];
        let side = match pos.side {
            PositionSide::Long => "LONG",
            PositionSide::Short => "SHORT",
        };
        let e = &case.expected;
        assert_eq!(side, e.side, "{} side", case.name);
        assert_eq!(
            pos.quantity.as_decimal(),
            d(&e.quantity),
            "{} qty",
            case.name
        );
        assert_eq!(
            pos.entry_price.as_decimal(),
            d(&e.avg_price),
            "{} avg",
            case.name
        );
        assert_eq!(
            pos.realized_pnl.amount(),
            d(&e.realized_pnl),
            "{} pnl",
            case.name
        );
        let want: Vec<Decimal> = e.per_fill_realized.iter().map(|s| d(s)).collect();
        assert_eq!(per_fill, want, "{} per-fill", case.name);
    }
}
