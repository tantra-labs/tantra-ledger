//! `match_lots_with_remainder` and IST holding-period tests (gap 0020 slice A).

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_core::{
    AccountId, Currency, Exchange, InstrumentId, OrderSide, PositionSide, Price, Quantity,
};
use tantra_ledger::portfolio::{AccountState, LotFill, TaxLot};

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

fn entry() -> NaiveDate {
    NaiveDate::from_ymd_opt(2025, 1, 1).unwrap()
}

#[test]
fn ist_date_makes_fill_long_term_where_utc_would_not() {
    // 2026-01-01T19:00Z == 2026-01-02 00:30 IST -> 366 days (UTC date: 365).
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("L1", 10, entry()));
    let ts = Utc.with_ymd_and_hms(2026, 1, 1, 19, 0, 0).unwrap();
    let m = acc.match_lots_with_remainder(&sell(10, ts));
    assert_eq!(m.matched.len(), 1);
    assert_eq!(m.matched[0].holding_period_days, 366);
    assert!(m.matched[0].is_long_term);
    assert_eq!(m.unmatched_quantity, Quantity::from_u64(0));
}

#[test]
fn just_before_ist_midnight_stays_short_term() {
    // 2026-01-01T18:29Z == 2026-01-01 23:59 IST -> 365 days, not long-term.
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("L1", 10, entry()));
    let ts = Utc.with_ymd_and_hms(2026, 1, 1, 18, 29, 0).unwrap();
    let m = acc.match_lots(&sell(10, ts));
    assert_eq!(m[0].holding_period_days, 365);
    assert!(!m[0].is_long_term);
}

#[test]
fn oversell_reports_unmatched_remainder() {
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.lots.push(lot("L1", 10, entry()));
    let ts = Utc.with_ymd_and_hms(2025, 6, 1, 5, 0, 0).unwrap();
    let m = acc.match_lots_with_remainder(&sell(25, ts));
    assert_eq!(m.matched.len(), 1);
    assert_eq!(m.matched[0].matched_quantity, Quantity::from_u64(10));
    assert_eq!(m.unmatched_quantity, Quantity::from_u64(15));
}

proptest! {
    #[test]
    fn matched_plus_unmatched_equals_fill(
        lots in proptest::collection::vec(1u64..1000, 0..6),
        fill_qty in 1u64..5000,
    ) {
        let mut acc = AccountState::new(Currency::Inr, vec![]);
        for (i, q) in lots.iter().enumerate() {
            acc.lots.push(lot(&format!("L{i}"), *q, entry()));
        }
        let ts = Utc.with_ymd_and_hms(2025, 6, 1, 5, 0, 0).unwrap();
        let m = acc.match_lots_with_remainder(&sell(fill_qty, ts));
        let matched: Decimal = m.matched.iter().map(|x| x.matched_quantity.value()).sum();
        prop_assert_eq!(matched + m.unmatched_quantity.value(), Decimal::from(fill_qty));
    }
}
