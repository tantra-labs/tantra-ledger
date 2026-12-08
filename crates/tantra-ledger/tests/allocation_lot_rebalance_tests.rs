//! Tests for the full-pool equal-weight lot rebalancer (tantra-ledger gap 0027).

use std::collections::BTreeMap;

use proptest::prelude::*;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use tantra_core::{
    Currency, Exchange, FeeBreakdown, FeeEstimateRequest, FeeSchedulePort, PortResult,
};
use tantra_ledger::allocation::{
    AllocationError, InstrumentId, Money, Price, Quantity, RebalanceConfig,
    prune_unaffordable_first_tranche, rebalance_equal_weight_lot_pool,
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
