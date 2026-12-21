//! Slice B of gap 0018: product-aware holdings accounts.

use chrono::{DateTime, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_ledger::journal::{
    AccountCode, DoubleEntryLedger, LedgerError, ProductType, TaxBreakdown,
};

const ALL: [ProductType; 4] = [
    ProductType::Delivery,
    ProductType::Intraday,
    ProductType::Options,
    ProductType::Futures,
];

fn ts() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 5, 9, 30, 0).unwrap()
}

fn funded() -> DoubleEntryLedger {
    let mut ledger = DoubleEntryLedger::new();
    ledger
        .record_opening_capital("cap", ts(), Decimal::from(10_000_000))
        .unwrap();
    ledger
}

fn charges(brokerage: i64) -> TaxBreakdown {
    TaxBreakdown {
        brokerage: Decimal::from(brokerage),
        ..TaxBreakdown::default()
    }
}

fn net(ledger: &DoubleEntryLedger, product: ProductType) -> Decimal {
    ledger.net_debit_balance(&AccountCode::holdings_for(product))
}

#[test]
fn holdings_for_maps_each_product_to_distinct_account() {
    assert_eq!(
        AccountCode::holdings_for(ProductType::Delivery).as_str(),
        AccountCode::HOLDINGS_EQUITY_DELIVERY
    );
    assert_eq!(
        AccountCode::holdings_for(ProductType::Intraday).as_str(),
        AccountCode::HOLDINGS_EQUITY_INTRADAY
    );
    assert_eq!(
        AccountCode::holdings_for(ProductType::Options).as_str(),
        AccountCode::HOLDINGS_OPTIONS
    );
    assert_eq!(
        AccountCode::holdings_for(ProductType::Futures).as_str(),
        AccountCode::HOLDINGS_FUTURES
    );
    for p in ALL {
        assert!(AccountCode::holdings_for(p).kind().is_some());
    }
}

#[test]
fn buy_sell_round_trip_lands_in_right_account() {
    for product in ALL {
        let mut ledger = funded();
        ledger
            .record_buy_for(product, "b", ts(), Decimal::from(1000), &charges(10))
            .unwrap();
        assert_eq!(net(&ledger, product), Decimal::from(1000));
        for other in ALL.into_iter().filter(|o| *o != product) {
            assert_eq!(net(&ledger, other), Decimal::ZERO);
        }
        assert!(ledger.verify_accounting_identity().is_ok());

        ledger
            .record_sell_for(
                product,
                "s",
                ts(),
                Decimal::from(1200),
                Decimal::from(1000),
                &charges(10),
            )
            .unwrap();
        assert_eq!(net(&ledger, product), Decimal::ZERO);
        for other in ALL.into_iter().filter(|o| *o != product) {
            assert_eq!(net(&ledger, other), Decimal::ZERO);
        }
        assert!(ledger.verify_accounting_identity().is_ok());
        assert!(ledger.verify_double_entry_balance());
    }
}

#[test]
fn identity_holds_with_mixed_products() {
    let mut ledger = funded();
    for (i, product) in ALL.into_iter().enumerate() {
        ledger
            .record_buy_for(
                product,
                &format!("b{i}"),
                ts(),
                Decimal::from(500 * (i as i64 + 1)),
                &charges(5),
            )
            .unwrap();
    }
    assert_eq!(ledger.holdings_balance(), Decimal::from(500));
    assert_eq!(ledger.total_holdings_balance(), Decimal::from(5000));
    assert!(ledger.verify_accounting_identity().is_ok());
    assert!(ledger.verify_double_entry_balance());
}

#[test]
fn delivery_wrappers_match_for_delivery() {
    let mut a = funded();
    let mut b = funded();
    a.record_buy("b", ts(), Decimal::from(1000), &charges(10))
        .unwrap();
    b.record_buy_for(
        ProductType::Delivery,
        "b",
        ts(),
        Decimal::from(1000),
        &charges(10),
    )
    .unwrap();
    a.record_sell(
        "s",
        ts(),
        Decimal::from(900),
        Decimal::from(1000),
        &charges(10),
    )
    .unwrap();
    b.record_sell_for(
        ProductType::Delivery,
        "s",
        ts(),
        Decimal::from(900),
        Decimal::from(1000),
        &charges(10),
    )
    .unwrap();
    assert_eq!(a.transactions(), b.transactions());
    assert_eq!(a.transactions()[1].description(), "Equity buy execution");
    assert_eq!(a.transactions()[2].description(), "Equity sell execution");
    assert_eq!(a.holdings_balance(), b.holdings_balance());
    assert_eq!(a.total_holdings_balance(), a.holdings_balance());
}

#[test]
fn non_delivery_description_includes_product() {
    let mut ledger = funded();
    ledger
        .record_buy_for(
            ProductType::Intraday,
            "b",
            ts(),
            Decimal::from(100),
            &charges(1),
        )
        .unwrap();
    assert!(ledger.transactions()[1].description().contains("INTRADAY"));
}

#[test]
fn duplicate_tx_id_rejected_for_product_helpers() {
    let mut ledger = funded();
    ledger
        .record_buy_for(
            ProductType::Futures,
            "dup",
            ts(),
            Decimal::from(100),
            &charges(1),
        )
        .unwrap();
    let err = ledger
        .record_buy_for(
            ProductType::Futures,
            "dup",
            ts(),
            Decimal::from(100),
            &charges(1),
        )
        .unwrap_err();
    assert!(matches!(err, LedgerError::DuplicateEntry(_)));
    let err = ledger
        .record_sell_for(
            ProductType::Options,
            "dup",
            ts(),
            Decimal::from(100),
            Decimal::from(50),
            &charges(1),
        )
        .unwrap_err();
    assert!(matches!(err, LedgerError::DuplicateEntry(_)));
}

proptest! {
    #[test]
    fn random_product_sequences_stay_balanced(
        ops in proptest::collection::vec((0usize..4, 1i64..100_000, 0i64..50, 0i64..50_000), 1..20)
    ) {
        let mut ledger = funded();
        for (i, (p, notional, brokerage, sell_proceeds)) in ops.into_iter().enumerate() {
            let product = ALL[p];
            let notional = Decimal::from(notional);
            ledger
                .record_buy_for(product, &format!("b{i}"), ts(), notional, &charges(brokerage))
                .unwrap();
            let proceeds = Decimal::from(sell_proceeds) + Decimal::ONE;
            ledger
                .record_sell_for(
                    product,
                    &format!("s{i}"),
                    ts(),
                    proceeds,
                    notional,
                    &charges(brokerage),
                )
                .unwrap();
            prop_assert_eq!(ledger.total_debits(), ledger.total_credits());
            prop_assert!(ledger.verify_accounting_identity().is_ok());
        }
    }
}
