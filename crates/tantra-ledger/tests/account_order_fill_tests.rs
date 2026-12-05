//! Contract tests for `AccountState::apply_order_fill` / `net_quantity`.

use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use std::str::FromStr;
use tantra_core::Exchange;
use tantra_ledger::portfolio::{
    AccountFillError, AccountState, Currency, InstrumentId, Money, OrderSide, PositionSide, Price,
    Quantity,
};

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}
fn inst() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap()
}
fn ts(sec: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + sec, 0).unwrap()
}
fn acct(cash: &str) -> AccountState {
    let mut a = AccountState::new(Currency::Inr, vec![]);
    a.cash = Money::inr(d(cash));
    a
}
fn fill(
    a: &mut AccountState,
    side: OrderSide,
    q: u64,
    p: &str,
    fee: &str,
    t: i64,
) -> Result<Money, AccountFillError> {
    a.apply_order_fill(
        &inst(),
        side,
        Quantity::from_u64(q),
        Price::from_rupees(p).unwrap(),
        Money::inr(d(fee)),
        ts(t),
    )
}

#[test]
fn buy_then_partial_sell_realizes_pnl() {
    let mut a = acct("100000");
    assert_eq!(
        fill(&mut a, OrderSide::Buy, 100, "100", "0", 0)
            .unwrap()
            .amount(),
        d("0")
    );
    let pnl = fill(&mut a, OrderSide::Sell, 40, "110", "0", 1).unwrap();
    assert_eq!(pnl.amount(), d("400"));
    assert_eq!(a.net_quantity(&inst()), d("60"));
    assert_eq!(a.positions[0].realized_pnl.amount(), d("400"));
    assert_eq!(a.positions[0].updated_at, ts(1));
}

#[test]
fn buy_averages_entry_price() {
    let mut a = acct("0");
    fill(&mut a, OrderSide::Buy, 100, "100", "0", 0).unwrap();
    fill(&mut a, OrderSide::Buy, 100, "110", "0", 1).unwrap();
    assert_eq!(a.positions[0].entry_price.value(), d("105"));
    assert_eq!(a.net_quantity(&inst()), d("200"));
}

#[test]
fn short_then_buy_back_profit() {
    let mut a = acct("0");
    fill(&mut a, OrderSide::Sell, 50, "200", "0", 0).unwrap();
    assert_eq!(a.net_quantity(&inst()), d("-50"));
    assert_eq!(a.positions[0].side, PositionSide::Short);
    let pnl = fill(&mut a, OrderSide::Buy, 50, "180", "0", 1).unwrap();
    assert_eq!(pnl.amount(), d("1000"));
    assert_eq!(a.net_quantity(&inst()), d("0"));
}

#[test]
fn flip_long_to_short_in_one_fill() {
    let mut a = acct("0");
    fill(&mut a, OrderSide::Buy, 10, "100", "0", 0).unwrap();
    let pnl = fill(&mut a, OrderSide::Sell, 25, "90", "0", 1).unwrap();
    assert_eq!(pnl.amount(), d("-100"));
    assert_eq!(a.net_quantity(&inst()), d("-15"));
    assert_eq!(a.positions[0].side, PositionSide::Short);
    assert_eq!(a.positions[0].entry_price.value(), d("90"));
}

#[test]
fn cash_after_fees_both_sides() {
    let mut a = acct("10000");
    fill(&mut a, OrderSide::Buy, 10, "100", "5", 0).unwrap();
    assert_eq!(a.cash.amount(), d("8995"));
    fill(&mut a, OrderSide::Sell, 10, "100", "5", 1).unwrap();
    assert_eq!(a.cash.amount(), d("9990"));
}

#[test]
fn closed_position_stays_at_zero_quantity() {
    let mut a = acct("0");
    fill(&mut a, OrderSide::Buy, 10, "100", "0", 0).unwrap();
    fill(&mut a, OrderSide::Sell, 10, "100", "0", 1).unwrap();
    assert_eq!(a.positions.len(), 1);
    assert_eq!(a.positions[0].quantity.value(), d("0"));
    assert_eq!(a.net_quantity(&inst()), d("0"));
}

#[test]
fn net_quantity_absent_is_zero() {
    assert_eq!(acct("0").net_quantity(&inst()), d("0"));
}

#[test]
fn currency_mismatch_is_typed_error_and_leaves_state_untouched() {
    let mut a = acct("1000");
    let r = a.apply_order_fill(
        &inst(),
        OrderSide::Buy,
        Quantity::from_u64(1),
        Price::from_rupees("10").unwrap(),
        Money::new(d("1"), Currency::Usd),
        ts(0),
    );
    assert!(matches!(r, Err(AccountFillError::CurrencyMismatch { .. })));
    assert_eq!(a.cash.amount(), d("1000"));
    assert!(a.positions.is_empty());
}

#[test]
fn golden_sequence() {
    let mut a = acct("0");
    let p1 = fill(&mut a, OrderSide::Buy, 100, "100", "1", 0).unwrap();
    assert_eq!(a.cash.amount(), d("-10001"));
    let p2 = fill(&mut a, OrderSide::Sell, 40, "110", "1", 1).unwrap();
    assert_eq!(a.cash.amount(), d("-5602"));
    let p3 = fill(&mut a, OrderSide::Sell, 80, "105", "1", 2).unwrap();
    assert_eq!(a.cash.amount(), d("2797"));
    assert_eq!(
        (p1.amount(), p2.amount(), p3.amount()),
        (d("0"), d("400"), d("300"))
    );
    assert_eq!(a.net_quantity(&inst()), d("-20"));
    assert_eq!(a.positions[0].realized_pnl.amount(), d("700"));
    assert_eq!(a.positions[0].entry_price.value(), d("105"));
    assert_eq!(a.positions[0].updated_at, ts(2));
}
