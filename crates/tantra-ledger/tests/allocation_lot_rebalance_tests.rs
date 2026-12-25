//! Tests for the full-pool equal-weight lot rebalancer (tantra-ledger gap 0027).

use std::collections::BTreeMap;

use chrono::NaiveDate;
use proptest::prelude::*;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use tantra_core::{
    Currency, Exchange, FeeBreakdown, FeeEstimateRequest, FeeSchedulePort, PortResult,
};
use tantra_ledger::allocation::{
    AllocationError, InstrumentId, LotSipConfig, LotSipSession, LotSipSimulation, Money, Price,
    Quantity, RebalanceConfig, prune_unaffordable_first_tranche, rebalance_equal_weight_lot_pool,
    simulate_equal_weight_lot_sip,
};

fn id(s: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, s).unwrap()
}

fn px(v: Decimal) -> Price {
    Price::try_new(v).unwrap()
}

fn q(v: Decimal) -> Quantity {
    Quantity::try_new(v).unwrap()
}

fn inr(v: Decimal) -> Money {
    Money::new(v, Currency::Inr)
}

struct ZeroFee;
impl FeeSchedulePort for ZeroFee {
    fn schedule_id(&self) -> &str {
        "zero"
    }
    fn estimate_order_fees(&self, _r: &FeeEstimateRequest) -> PortResult<FeeBreakdown> {
        Ok(FeeBreakdown::zero(Currency::Inr))
    }
}

/// Flat 0.1% of notional as brokerage.
struct RateFee;
impl FeeSchedulePort for RateFee {
    fn schedule_id(&self) -> &str {
        "rate-0.1pct"
    }
    fn estimate_order_fees(&self, r: &FeeEstimateRequest) -> PortResult<FeeBreakdown> {
        let mut f = FeeBreakdown::zero(Currency::Inr);
        f.brokerage = Money::inr(r.price.value() * r.quantity.value() * dec!(0.001));
        Ok(f)
    }
}

fn prices3() -> BTreeMap<InstrumentId, Price> {
    BTreeMap::from([
        (id("AAA"), px(dec!(100))),
        (id("BBB"), px(dec!(200))),
        (id("CCC"), px(dec!(400))),
    ])
}

fn no_sweep() -> RebalanceConfig {
    RebalanceConfig {
        sweep_residual: false,
        basket_size: None,
    }
}

#[test]
fn golden_three_stock_no_sweep() {
    let plan = rebalance_equal_weight_lot_pool(
        &prices3(),
        &BTreeMap::new(),
        inr(dec!(0)),
        dec!(1),
        &ZeroFee,
        &no_sweep(),
    )
    .unwrap();
    assert_eq!(plan.sip_budget.amount(), dec!(700));
    assert_eq!(plan.total_equity_before_trades.amount(), dec!(700));
    let target = plan.per_stock_target.amount();
    assert!(target > dec!(233.33) && target < dec!(233.34));
    assert_eq!(plan.target_quantities[&id("AAA")].value(), dec!(2));
    assert_eq!(plan.target_quantities[&id("BBB")].value(), dec!(1));
    assert_eq!(plan.target_quantities[&id("CCC")].value(), dec!(0));
    assert_eq!(plan.buys[&id("AAA")].value(), dec!(2));
    assert_eq!(plan.buys[&id("BBB")].value(), dec!(1));
    assert!(!plan.buys.contains_key(&id("CCC")));
    assert_eq!(plan.cash_after.amount(), dec!(300));
    assert_eq!(plan.unaffordable, vec![id("CCC")]);
}

#[test]
fn golden_three_stock_with_sweep() {
    let plan = rebalance_equal_weight_lot_pool(
        &prices3(),
        &BTreeMap::new(),
        inr(dec!(0)),
        dec!(1),
        &ZeroFee,
        &RebalanceConfig::default(),
    )
    .unwrap();
    // After 2xAAA + 1xBBB (cash 300): underweight values AAA 200, BBB 200,
    // CCC 0 vs target ~233.33. CCC (price 400 > cash 300) is skipped; AAA/BBB
    // tie on gap so cheaper AAA first (value 300, no longer underweight), then
    // BBB (price 200 <= cash 200). Cash ends at 0.
    assert_eq!(plan.buys[&id("AAA")].value(), dec!(3));
    assert_eq!(plan.buys[&id("BBB")].value(), dec!(2));
    assert_eq!(plan.cash_after.amount(), dec!(0));
    assert_eq!(plan.unaffordable, vec![id("CCC")]);
}

#[test]
fn sells_before_buys_and_cash_conserved() {
    let prices = BTreeMap::from([(id("WIN"), px(dec!(100))), (id("LAG"), px(dec!(100)))]);
    let held = BTreeMap::from([(id("WIN"), q(dec!(10)))]);
    let plan = rebalance_equal_weight_lot_pool(
        &prices,
        &held,
        inr(dec!(0)),
        dec!(0),
        &ZeroFee,
        &no_sweep(),
    )
    .unwrap();
    assert_eq!(plan.sells[&id("WIN")].value(), dec!(5));
    assert_eq!(plan.buys[&id("LAG")].value(), dec!(5));
    assert_eq!(plan.cash_after.amount(), dec!(0));
    assert!(plan.unaffordable.is_empty());
}

#[test]
fn zero_lots_is_cashless_rebalance() {
    let prices = BTreeMap::from([(id("A"), px(dec!(50))), (id("B"), px(dec!(50)))]);
    let held = BTreeMap::from([(id("A"), q(dec!(4)))]);
    let plan = rebalance_equal_weight_lot_pool(
        &prices,
        &held,
        inr(dec!(0)),
        dec!(0),
        &ZeroFee,
        &RebalanceConfig::default(),
    )
    .unwrap();
    assert_eq!(plan.sip_budget.amount(), dec!(0));
    assert_eq!(plan.sells[&id("A")].value(), dec!(2));
    assert_eq!(plan.buys[&id("B")].value(), dec!(2));
}

#[test]
fn fee_conservation() {
    let held = BTreeMap::from([(id("AAA"), q(dec!(7)))]);
    let prices = prices3();
    let plan = rebalance_equal_weight_lot_pool(
        &prices,
        &held,
        inr(dec!(1000)),
        dec!(2),
        &RateFee,
        &RebalanceConfig::default(),
    )
    .unwrap();
    let mut final_value = Decimal::ZERO;
    for (k, p) in &prices {
        let mut qty = held.get(k).map_or(Decimal::ZERO, |x| x.value());
        qty -= plan.sells.get(k).map_or(Decimal::ZERO, |x| x.value());
        qty += plan.buys.get(k).map_or(Decimal::ZERO, |x| x.value());
        final_value += qty * p.value();
    }
    assert!(plan.fees.amount() > Decimal::ZERO);
    assert_eq!(
        plan.total_equity_before_trades.amount() - plan.fees.amount(),
        plan.cash_after.amount() + final_value
    );
    assert!(plan.cash_after.amount() >= Decimal::ZERO);
}

#[test]
fn prune_drops_high_ticket() {
    let prices = BTreeMap::from([
        (id("A"), px(dec!(100))),
        (id("B"), px(dec!(100))),
        (id("BIG"), px(dec!(5000))),
    ]);
    // budget 5200 / 3 = 1733.33; BIG exceeds it.
    let (active, ignored) =
        prune_unaffordable_first_tranche(&prices, inr(dec!(0)), dec!(1)).unwrap();
    assert_eq!(ignored, vec![id("BIG")]);
    assert_eq!(active.len(), 2);
    assert!(!active.contains_key(&id("BIG")));
}

#[test]
fn prune_keeps_all_when_all_or_none_exceed() {
    let prices = BTreeMap::from([(id("A"), px(dec!(100))), (id("B"), px(dec!(200)))]);
    // None above: budget 300/2 = 150 -> B(200) above, so use bigger lots.
    let (active, ignored) =
        prune_unaffordable_first_tranche(&prices, inr(dec!(0)), dec!(10)).unwrap();
    assert_eq!(active.len(), 2);
    assert!(ignored.is_empty());
    // All above: zero budget.
    let (active, ignored) =
        prune_unaffordable_first_tranche(&prices, inr(dec!(0)), dec!(0)).unwrap();
    assert_eq!(active.len(), 2);
    assert!(ignored.is_empty());
}

#[test]
fn negative_cases() {
    let prices = prices3();
    let cfg = RebalanceConfig::default();
    let run = |held: &BTreeMap<InstrumentId, Quantity>,
               cash: Money,
               lots: Decimal,
               cfg: &RebalanceConfig| {
        rebalance_equal_weight_lot_pool(&prices, held, cash, lots, &ZeroFee, cfg)
    };
    let empty = BTreeMap::new();
    assert!(matches!(
        run(&empty, inr(dec!(0)), dec!(-1), &cfg),
        Err(AllocationError::InvalidArgument(_))
    ));
    let stray = BTreeMap::from([(id("ZZZ"), q(dec!(1)))]);
    assert!(matches!(
        run(&stray, inr(dec!(0)), dec!(1), &cfg),
        Err(AllocationError::InvalidArgument(_))
    ));
    // Zero-fee port reports INR; a USD pool must be rejected only if fees are
    // non-zero, so exercise the mismatch via a USD book with a trade.
    assert!(matches!(
        run(&empty, Money::new(dec!(1000), Currency::Usd), dec!(1), &cfg),
        Err(AllocationError::InvalidArgument(_))
    ));
    let small = RebalanceConfig {
        sweep_residual: true,
        basket_size: Some(2),
    };
    assert!(matches!(
        run(&empty, inr(dec!(0)), dec!(1), &small),
        Err(AllocationError::InvalidArgument(_))
    ));
}

proptest! {
    #[test]
    fn invariants_hold(
        raw in prop::collection::vec((1u32..5000, 0u32..50), 2..=6),
        cash in 0u32..1_000_000,
        lots in 0u32..5,
    ) {
        let mut prices = BTreeMap::new();
        let mut held = BTreeMap::new();
        for (i, (p, h)) in raw.iter().enumerate() {
            let k = id(&format!("S{i}"));
            prices.insert(k.clone(), px(Decimal::from(*p)));
            if *h > 0 {
                held.insert(k, q(Decimal::from(*h)));
            }
        }
        let run = || rebalance_equal_weight_lot_pool(
            &prices, &held, inr(Decimal::from(cash)), Decimal::from(lots),
            &RateFee, &RebalanceConfig::default(),
        ).unwrap();
        let plan = run();
        prop_assert!(plan.cash_after.amount() >= Decimal::ZERO);
        let mut final_value = Decimal::ZERO;
        for (k, p) in &prices {
            let mut qty = held.get(k).map_or(Decimal::ZERO, |x| x.value());
            qty -= plan.sells.get(k).map_or(Decimal::ZERO, |x| x.value());
            qty += plan.buys.get(k).map_or(Decimal::ZERO, |x| x.value());
            prop_assert!(qty >= Decimal::ZERO);
            prop_assert_eq!(qty, qty.floor());
            final_value += qty * p.value();
        }
        prop_assert_eq!(
            plan.total_equity_before_trades.amount() - plan.fees.amount(),
            plan.cash_after.amount() + final_value
        );
        prop_assert_eq!(plan, run());
    }
}

// ---- simulate_equal_weight_lot_sip (tantra-ledger gap 0027, slice 2) ----

fn day(n: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2024, 1, n).unwrap()
}

fn sess(n: u32, ps: &[(&str, Decimal)], lots: Decimal) -> LotSipSession {
    LotSipSession {
        date: day(n),
        prices: ps.iter().map(|(k, v)| (id(k), px(*v))).collect(),
        lots,
    }
}

fn sip_cfg(ignore: bool) -> LotSipConfig {
    LotSipConfig {
        rebalance: RebalanceConfig::default(),
        ignore_unaffordable: ignore,
    }
}

#[test]
fn sip_golden_three_sessions() {
    let sessions = [
        sess(1, &[("A", dec!(100)), ("B", dec!(100))], dec!(1)),
        sess(2, &[("A", dec!(100)), ("B", dec!(200))], dec!(1)),
        sess(3, &[("A", dec!(100)), ("B", dec!(200))], dec!(0)),
    ];
    let sim =
        simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &ZeroFee, &sip_cfg(false)).unwrap();
    let eq: Vec<Decimal> = sim.equity_curve.iter().map(|(_, m)| m.amount()).collect();
    assert_eq!(eq, vec![dec!(200), dec!(600), dec!(600)]);
    assert_eq!(sim.final_holdings[&id("A")].value(), dec!(3));
    assert_eq!(sim.final_holdings[&id("B")].value(), dec!(1));
    assert_eq!(sim.final_cash.amount(), dec!(100));
    assert_eq!(sim.total_contributed.amount(), dec!(500));
    assert_eq!(sim.rebalances.len(), 3);
    assert!(sim.never_held.is_empty());
    assert!(sim.ignored_unaffordable.is_empty());
}

#[test]
fn sip_late_listing_enters_denominator_later() {
    let sessions = [
        sess(1, &[("A", dec!(100))], dec!(1)),
        sess(2, &[("A", dec!(100)), ("B", dec!(100))], dec!(1)),
    ];
    let sim =
        simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &ZeroFee, &sip_cfg(false)).unwrap();
    assert_eq!(sim.rebalances[0].plan.target_quantities.len(), 1);
    assert_eq!(sim.rebalances[1].plan.target_quantities.len(), 2);
    assert_eq!(sim.final_holdings[&id("B")].value(), dec!(1));
    assert!(sim.never_held.is_empty());
}

#[test]
fn sip_ignore_unaffordable_is_permanent() {
    let ps = [("A", dec!(100)), ("B", dec!(100)), ("BIG", dec!(5000))];
    let sessions = [sess(1, &ps, dec!(1)), sess(2, &ps, dec!(1))];
    let sim =
        simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &ZeroFee, &sip_cfg(true)).unwrap();
    assert_eq!(sim.ignored_unaffordable, vec![id("BIG")]);
    assert_eq!(sim.never_held, vec![id("BIG")]);
    for r in &sim.rebalances {
        assert!(!r.plan.target_quantities.contains_key(&id("BIG")));
    }
}

#[test]
fn sip_cashless_session_keeps_contributions_and_equity() {
    let ps = [("A", dec!(100)), ("B", dec!(100))];
    let sessions = [
        sess(1, &ps, dec!(1)),
        sess(2, &ps, dec!(1)),
        sess(3, &ps, dec!(0)),
    ];
    let sim =
        simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &ZeroFee, &sip_cfg(false)).unwrap();
    assert_eq!(sim.total_contributed.amount(), dec!(400));
    assert_eq!(sim.rebalances[2].plan.sip_budget.amount(), dec!(0));
    assert_eq!(
        sim.equity_curve[2].1.amount(),
        sim.equity_curve[1].1.amount()
    );

    let fee =
        simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &RateFee, &sip_cfg(false)).unwrap();
    assert_eq!(fee.total_contributed.amount(), dec!(400));
    assert!(fee.equity_curve[2].1.amount() <= fee.equity_curve[1].1.amount());
}

#[test]
fn sip_negative_cases() {
    let ps = [("A", dec!(100)), ("B", dec!(100))];
    let cfg = sip_cfg(false);
    let bad = |r: Result<_, AllocationError>| matches!(r, Err(AllocationError::InvalidArgument(_)));
    assert!(bad(simulate_equal_weight_lot_sip(
        inr(dec!(0)),
        &[],
        &ZeroFee,
        &cfg
    )
    .map(|_| ())));
    let same = [sess(2, &ps, dec!(1)), sess(2, &ps, dec!(1))];
    assert!(bad(simulate_equal_weight_lot_sip(
        inr(dec!(0)),
        &same,
        &ZeroFee,
        &cfg
    )
    .map(|_| ())));
    let back = [sess(3, &ps, dec!(1)), sess(2, &ps, dec!(1))];
    assert!(bad(simulate_equal_weight_lot_sip(
        inr(dec!(0)),
        &back,
        &ZeroFee,
        &cfg
    )
    .map(|_| ())));
    let one = [sess(1, &ps, dec!(1))];
    let usd = Money::new(dec!(1000), Currency::Usd);
    assert!(bad(simulate_equal_weight_lot_sip(
        usd, &one, &ZeroFee, &cfg
    )
    .map(|_| ())));
    let empty_prices = [sess(1, &[], dec!(1))];
    assert!(bad(simulate_equal_weight_lot_sip(
        inr(dec!(0)),
        &empty_prices,
        &ZeroFee,
        &cfg
    )
    .map(|_| ())));
}

proptest! {
    #[test]
    fn sip_invariants_hold(
        raw in prop::collection::vec(1u32..3000, 2..=4),
        cash in 0u32..100_000,
        lots in prop::collection::vec(0u32..4, 2..=4),
    ) {
        let names: Vec<(String, Decimal)> = raw
            .iter()
            .enumerate()
            .map(|(i, p)| (format!("S{i}"), Decimal::from(*p)))
            .collect();
        let sessions: Vec<LotSipSession> = lots
            .iter()
            .enumerate()
            .map(|(i, l)| LotSipSession {
                date: day(i as u32 + 1),
                prices: names.iter().map(|(k, v)| (id(k), px(*v))).collect(),
                lots: Decimal::from(*l),
            })
            .collect();
        let run = || simulate_equal_weight_lot_sip(
            inr(Decimal::from(cash)), &sessions, &RateFee, &sip_cfg(false),
        ).unwrap();
        let sim = run();
        prop_assert!(sim.final_cash.amount() >= Decimal::ZERO);
        for r in &sim.rebalances {
            prop_assert!(r.plan.cash_after.amount() >= Decimal::ZERO);
        }
        for q in sim.final_holdings.values() {
            prop_assert_eq!(q.value(), q.value().floor());
        }
        let fees: Decimal = sim.rebalances.iter().map(|r| r.plan.fees.amount()).sum();
        let final_equity = sim.equity_curve.last().unwrap().1.amount();
        prop_assert_eq!(sim.total_contributed.amount() - fees, final_equity);
        prop_assert_eq!(sim, run());
    }
}

#[test]
fn lot_sip_types_round_trip_through_json() {
    let sessions = [
        sess(1, &[("A", dec!(100)), ("B", dec!(100))], dec!(1)),
        sess(2, &[("A", dec!(100)), ("B", dec!(200))], dec!(1)),
    ];
    // Wire shape: sessions and config deserialize from JSON (wasm/FFI input).
    let sessions_json = serde_json::to_string(&sessions).unwrap();
    let back: Vec<LotSipSession> = serde_json::from_str(&sessions_json).unwrap();
    assert_eq!(back, sessions);
    let cfg = sip_cfg(true);
    let cfg_back: LotSipConfig =
        serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(cfg_back, cfg);
    // Output round-trips, with decimals string-encoded on the wire.
    let sim = simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &ZeroFee, &cfg).unwrap();
    let json = serde_json::to_string(&sim).unwrap();
    let sim_back: LotSipSimulation = serde_json::from_str(&json).unwrap();
    assert_eq!(sim_back, sim);
}

#[test]
fn sip_held_but_absent_instrument_is_marked_to_last_price() {
    let sessions = [
        sess(1, &[("A", dec!(100)), ("B", dec!(100))], dec!(1)),
        sess(2, &[("A", dec!(100))], dec!(0)),
    ];
    let sim =
        simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &ZeroFee, &sip_cfg(false)).unwrap();
    let eq: Vec<Decimal> = sim.equity_curve.iter().map(|(_, m)| m.amount()).collect();
    assert_eq!(eq, vec![dec!(200), dec!(200)]);
    assert_eq!(sim.stale_valuations.len(), 1);
    let sv = &sim.stale_valuations[0];
    assert_eq!(sv.date, day(2));
    assert_eq!(sv.instrument, id("B"));
    assert_eq!(sv.priced_on, day(1));
    assert_eq!(sv.price, px(dec!(100)));
}

#[test]
fn sip_fully_priced_has_no_stale_valuations() {
    let sessions = [
        sess(1, &[("A", dec!(100)), ("B", dec!(100))], dec!(1)),
        sess(2, &[("A", dec!(100)), ("B", dec!(200))], dec!(1)),
    ];
    let sim =
        simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &ZeroFee, &sip_cfg(false)).unwrap();
    assert!(sim.stale_valuations.is_empty());
    let eq: Vec<Decimal> = sim.equity_curve.iter().map(|(_, m)| m.amount()).collect();
    assert_eq!(eq, vec![dec!(200), dec!(600)]);
    assert_eq!(sim.ever_held, vec![id("A"), id("B")]);
}

#[test]
fn sip_ever_held_includes_fully_sold_instrument() {
    let sessions = [
        sess(1, &[("A", dec!(100)), ("B", dec!(100))], dec!(1)),
        sess(2, &[("A", dec!(100)), ("B", dec!(100000))], dec!(0)),
    ];
    let sim =
        simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &ZeroFee, &sip_cfg(false)).unwrap();
    assert_eq!(sim.final_holdings[&id("B")].value(), dec!(0));
    assert!(sim.ever_held.contains(&id("B")));
    assert!(sim.never_held.contains(&id("B")));
}

#[test]
fn sip_json_without_new_fields_deserializes_empty() {
    let sessions = [sess(1, &[("A", dec!(100))], dec!(1))];
    let sim =
        simulate_equal_weight_lot_sip(inr(dec!(0)), &sessions, &ZeroFee, &sip_cfg(false)).unwrap();
    let mut v: serde_json::Value = serde_json::to_value(&sim).unwrap();
    let o = v.as_object_mut().unwrap();
    o.remove("stale_valuations");
    o.remove("ever_held");
    let back: LotSipSimulation = serde_json::from_value(v).unwrap();
    assert!(back.stale_valuations.is_empty());
    assert!(back.ever_held.is_empty());
}
