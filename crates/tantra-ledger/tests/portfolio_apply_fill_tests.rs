//! Side-aware position fills via `AccountState::apply_position_fill`
//! (closes gap 0015: the legacy side-blind `apply_fill` booked a
//! same-direction fill as a close).
//!
//! Covers add (re-average), reduce, reverse (flip), short realized PnL, and a
//! proptest that the net position equals the signed sum of the fills.

use chrono::{DateTime, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_core::{Exchange, InstrumentId};
use tantra_ledger::portfolio::{AccountState, Currency, OrderSide, PositionSide, Price, Quantity};

fn reliance() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap()
}

fn ts() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 9, 30, 0).unwrap()
}

fn px(s: &str) -> Price {
    Price::from_rupees(s).unwrap()
}

fn qty(n: u64) -> Quantity {
    Quantity::from_u64(n)
}

fn fresh() -> AccountState {
    AccountState::new(Currency::Inr, Vec::new())
}

fn fill(acct: &mut AccountState, side: OrderSide, n: u64, price: &str) -> Decimal {
    acct.apply_position_fill(&reliance(), side, qty(n), px(price), ts())
        .unwrap()
        .amount()
}

#[test]
fn same_direction_buy_adds_and_reaverages_without_realizing() {
    let mut a = fresh();
    assert_eq!(fill(&mut a, OrderSide::Buy, 10, "2000"), Decimal::ZERO);
    assert_eq!(fill(&mut a, OrderSide::Buy, 10, "2100"), Decimal::ZERO);
    let p = &a.positions[0];
    assert_eq!(p.side, PositionSide::Long);
    assert_eq!(p.quantity.value(), Decimal::from(20));
    assert_eq!(p.entry_price.value(), Decimal::from(2050));
}

#[test]
fn sell_reduces_long_and_realizes_pnl() {
    let mut a = fresh();
    fill(&mut a, OrderSide::Buy, 10, "2000");
    let pnl = fill(&mut a, OrderSide::Sell, 4, "2015");
    assert_eq!(pnl, Decimal::from(60));
    assert_eq!(a.positions[0].quantity.value(), Decimal::from(6));
    assert_eq!(a.positions[0].side, PositionSide::Long);
}

#[test]
fn full_close_keeps_zero_quantity_position() {
    let mut a = fresh();
    fill(&mut a, OrderSide::Buy, 10, "2000");
    let pnl = fill(&mut a, OrderSide::Sell, 10, "2050");
    assert_eq!(pnl, Decimal::from(500));
    assert_eq!(a.positions[0].quantity.value(), Decimal::ZERO);
}

#[test]
fn long_to_short_reversal_opens_new_leg_at_fill_price() {
    let mut a = fresh();
    fill(&mut a, OrderSide::Buy, 10, "2000");
    let pnl = fill(&mut a, OrderSide::Sell, 15, "2100");
    assert_eq!(pnl, Decimal::from(1000));
    let p = &a.positions[0];
    assert_eq!(p.side, PositionSide::Short);
    assert_eq!(p.quantity.value(), Decimal::from(5));
    assert_eq!(p.entry_price.value(), Decimal::from(2100));
}

#[test]
fn short_buyback_profit_partial_and_full() {
    let mut a = fresh();
    fill(&mut a, OrderSide::Sell, 10, "2000");
    assert_eq!(a.positions[0].side, PositionSide::Short);
    let pnl = fill(&mut a, OrderSide::Buy, 4, "1950");
    assert_eq!(pnl, Decimal::from(200));
    assert_eq!(a.positions[0].quantity.value(), Decimal::from(6));
    let pnl = fill(&mut a, OrderSide::Buy, 6, "1950");
    assert_eq!(pnl, Decimal::from(300));
    assert_eq!(a.positions[0].quantity.value(), Decimal::ZERO);
}

#[test]
fn short_buyback_loss_is_negative() {
    let mut a = fresh();
    fill(&mut a, OrderSide::Sell, 10, "2000");
    let pnl = fill(&mut a, OrderSide::Buy, 10, "2050");
    assert_eq!(pnl, Decimal::from(-500));
}

#[test]
fn short_to_long_reversal_symmetric() {
    let mut a = fresh();
    fill(&mut a, OrderSide::Sell, 10, "2000");
    let pnl = fill(&mut a, OrderSide::Buy, 15, "1900");
    assert_eq!(pnl, Decimal::from(1000));
    let p = &a.positions[0];
    assert_eq!(p.side, PositionSide::Long);
    assert_eq!(p.quantity.value(), Decimal::from(5));
    assert_eq!(p.entry_price.value(), Decimal::from(1900));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// For any Buy/Sell sequence the position quantity is |net signed qty|
    /// and the side follows the sign.
    #[test]
    fn net_position_matches_signed_sum(
        fills in prop::collection::vec((any::<bool>(), 1u64..500u64, 900u64..1_200u64), 1..40),
    ) {
        let mut a = fresh();
        let mut net: i64 = 0;
        for (is_buy, n, price) in fills {
            let side = if is_buy { OrderSide::Buy } else { OrderSide::Sell };
            a.apply_position_fill(&reliance(), side, qty(n), px(&price.to_string()), ts())
                .unwrap();
            net += if is_buy { n as i64 } else { -(n as i64) };
        }
        let p = &a.positions[0];
        prop_assert_eq!(p.quantity.value(), Decimal::from(net.unsigned_abs()));
        if net > 0 {
            prop_assert_eq!(p.side, PositionSide::Long);
        } else if net < 0 {
            prop_assert_eq!(p.side, PositionSide::Short);
        }
    }
}
