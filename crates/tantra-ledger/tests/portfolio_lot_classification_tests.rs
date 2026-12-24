//! Product-aware lot matching and `TaxSummary::from_matched_lots` (gap 0020 slice B).

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_core::{
    AccountId, Currency, Exchange, InstrumentId, LotClassification, LotId, OrderSide, PositionSide,
    Price, Product, Quantity,
};
use tantra_ledger::portfolio::{AccountState, LotFill, TaxLot, TaxSummary};

fn inst() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap()
}

fn lot(id: &str, qty: u64, date: NaiveDate) -> TaxLot {
    TaxLot {
        lot_id: id.into(),
        account_id: AccountId::new("acct1"),
        instrument: inst(),
        side: PositionSide::Long,
        entry_price: Price::from_rupees("100").unwrap(),
        quantity: Quantity::from_u64(qty),
        remaining_quantity: Quantity::from_u64(qty),
        entry_date: date,
        created_at: Utc.with_ymd_and_hms(2025, 1, 1, 4, 0, 0).unwrap(),
        cost_basis: tantra_core::Money::notional(
            Price::from_rupees("100").unwrap(),
            Quantity::from_u64(qty),
            tantra_core::Currency::Inr,
        ),
    }
}

fn sell(qty: u64, ts: DateTime<Utc>) -> LotFill {
    LotFill {
        instrument: inst(),
        side: OrderSide::Sell,
        price: Price::from_rupees("110").unwrap(),
        quantity: Quantity::from_u64(qty),
        timestamp: ts,
    }
}

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn classify(id: &str, product: Product, threshold: Option<u32>) -> LotClassification {
    LotClassification {
        lot_id: LotId::new(id),
        product,
        holding_threshold_days: threshold,
    }
}

fn noon(y: i32, m: u32, day: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, day, 6, 0, 0).unwrap()
}

#[test]
fn intraday_sell_does_not_consume_delivery_lot() {
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("D1", 10, d(2025, 1, 1)));
    acc.set_lot_classification(LotClassification::delivery_equity(LotId::new("D1")));
    let m = acc.match_lots_for_product(&sell(10, noon(2025, 2, 1)), Product::Intraday);
    assert!(m.matched.is_empty());
    assert_eq!(m.unmatched_quantity, Quantity::from_u64(10));
    assert_eq!(acc.lots[0].remaining_quantity, Quantity::from_u64(10));

    let m = acc.match_lots_for_product(&sell(10, noon(2025, 2, 1)), Product::Delivery);
    assert_eq!(m.matched.len(), 1);
    assert_eq!(m.unmatched_quantity, Quantity::from_u64(0));
}

#[test]
fn unclassified_lot_is_delivery_and_intraday_lot_is_skipped() {
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("M1", 5, d(2025, 1, 1)));
    acc.lots.push(lot("U1", 5, d(2025, 1, 2)));
    acc.set_lot_classification(classify("M1", Product::Intraday, None));
    let m = acc.match_lots_for_product(&sell(10, noon(2025, 2, 1)), Product::Delivery);
    assert_eq!(m.matched.len(), 1);
    assert_eq!(m.matched[0].lot_id, LotId::new("U1"));
    assert_eq!(m.unmatched_quantity, Quantity::from_u64(5));
}

#[test]
fn threshold_none_never_long_term_and_some_30_long_at_31_days() {
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("N1", 1, d(2020, 1, 1)));
    acc.lots.push(lot("T1", 1, d(2025, 1, 1)));
    acc.set_lot_classification(classify("N1", Product::Delivery, None));
    acc.set_lot_classification(classify("T1", Product::Delivery, Some(30)));
    let m = acc.match_lots(&sell(2, noon(2025, 2, 1)));
    assert_eq!(m.len(), 2);
    assert!(!m[0].is_long_term);
    assert_eq!(m[1].holding_period_days, 31);
    assert!(m[1].is_long_term);

    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("T1", 1, d(2025, 1, 2)));
    acc.set_lot_classification(classify("T1", Product::Delivery, Some(30)));
    let m = acc.match_lots(&sell(1, noon(2025, 2, 1)));
    assert_eq!(m[0].holding_period_days, 30);
    assert!(!m[0].is_long_term);
}

#[test]
fn from_matched_lots_splits_short_and_long() {
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("LT", 4, d(2023, 1, 1)));
    acc.lots.push(lot("ST", 6, d(2025, 1, 1)));
    let m = acc.match_lots(&sell(10, noon(2025, 2, 1)));
    let s = TaxSummary::from_matched_lots(&m, d(2025, 1, 1), d(2025, 3, 31));
    assert_eq!(s.long_term_pnl.amount(), Decimal::from(40));
    assert_eq!(s.short_term_pnl.amount(), Decimal::from(60));
    assert_eq!(s.total_realized_pnl.amount(), Decimal::from(100));
    assert_eq!(s.total_sold_qty, 10);
    assert_eq!(s.period_start, d(2025, 1, 1));
    assert_eq!(s.period_end, d(2025, 3, 31));
}

#[test]
fn legacy_match_lots_unchanged_for_unclassified_lots() {
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("L1", 10, d(2025, 1, 1)));
    let m = acc.match_lots(&sell(
        10,
        Utc.with_ymd_and_hms(2026, 1, 1, 19, 0, 0).unwrap(),
    ));
    assert_eq!(m[0].holding_period_days, 366);
    assert!(m[0].is_long_term);
}

#[test]
fn account_state_serde_round_trip_with_classifications() {
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("L1", 10, d(2025, 1, 1)));
    acc.set_lot_classification(classify("L1", Product::Intraday, None));
    let json = serde_json::to_string(&acc).unwrap();
    let back: AccountState = serde_json::from_str(&json).unwrap();
    assert_eq!(back, acc);
    assert!(back.lot_classification(&LotId::new("L1")).is_some());

    // Older payloads without the field still deserialize.
    let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
    v.as_object_mut().unwrap().remove("lot_classifications");
    let old: AccountState = serde_json::from_value(v).unwrap();
    assert!(old.lot_classifications.is_empty());
}

#[test]
fn compaction_drops_classifications_of_removed_lots() {
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("L1", 5, d(2025, 1, 1)));
    acc.set_lot_classification(LotClassification::delivery_equity(LotId::new("L1")));
    acc.match_lots(&sell(5, noon(2025, 2, 1)));
    assert_eq!(acc.compact_exhausted_lots(), 1);
    assert!(acc.lot_classifications.is_empty());
}

proptest! {
    #[test]
    fn product_match_conserves_quantity_and_respects_product(
        lots in proptest::collection::vec((1u64..1000, any::<bool>()), 0..8),
        fill_qty in 1u64..5000,
        want_intraday in any::<bool>(),
    ) {
        let mut acc = AccountState::new(Currency::Inr, vec![]);
        for (i, (q, intraday)) in lots.iter().enumerate() {
            let id = format!("L{i}");
            acc.lots.push(lot(&id, *q, d(2025, 1, 1)));
            if *intraday {
                acc.set_lot_classification(classify(&id, Product::Intraday, None));
            }
        }
        let want = if want_intraday { Product::Intraday } else { Product::Delivery };
        let m = acc.match_lots_for_product(&sell(fill_qty, noon(2025, 6, 1)), want);
        let matched: Decimal = m.matched.iter().map(|x| x.matched_quantity.value()).sum();
        prop_assert_eq!(matched + m.unmatched_quantity.value(), Decimal::from(fill_qty));
        for ml in &m.matched {
            let eff = acc.lot_classification(&ml.lot_id).map_or(Product::Delivery, |c| c.product);
            prop_assert_eq!(eff, want);
        }
    }
}
