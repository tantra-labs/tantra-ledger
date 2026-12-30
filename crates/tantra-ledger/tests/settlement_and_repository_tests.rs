//! Gap 0033 items 2-4: single settlement path (trade-time Demat sell
//! blocking), risk-budget short/marked valuation, `&self` account-scoped
//! repositories.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use chrono::{NaiveDate, TimeZone, Utc};
use rust_decimal::Decimal;
use tantra_core::{
    AccountId, ClientOrderId, Currency, Exchange, FillReport, InstrumentId, Money, OrderSide,
    OrderStatus, OrderType, Price, Product, Quantity, TimeInForce,
};
use tantra_ledger::portfolio::{
    AccountState, DematError, DematHoldings, HeldPosition, PortfolioState, PositionSide,
    SettlementEngine,
};
use tantra_ledger::{
    AccountCode, DomainError, InMemoryLedgerRepository, InMemoryOrderRepository, LedgerRepository,
    OrderRecord, OrderRepository, Portfolio, Transaction, evaluate_risk_budget,
    evaluate_risk_budget_marked,
};

fn inst(sym: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, sym).unwrap()
}

fn sell_fill(trade_id: &str, qty: u64) -> FillReport {
    FillReport::new(
        trade_id,
        "ORD_1",
        uuid::Uuid::from_u128(7),
        inst("RELIANCE"),
        OrderSide::Sell,
        Price::from_rupees("2000").unwrap(),
        Quantity::from_u64(qty),
        "ALGO",
        Utc.with_ymd_and_hms(2026, 6, 1, 9, 15, 0).unwrap(),
        "acct1",
    )
    .with_product(Product::Delivery)
}

/// Execute a sell the way a caller does: build the instruction, then block.
fn execute_sell(
    engine: &SettlementEngine,
    holdings: &mut DematHoldings,
    trade_id: &str,
    qty: u64,
) -> Result<tantra_ledger::portfolio::SettlementInstruction, DematError> {
    let instr = engine.create_instruction(&sell_fill(trade_id, qty), "acct1".to_string());
    holdings.block_for_delivery(
        instr.instrument.clone(),
        instr.quantity,
        instr.settle_date,
        instr.trade_id.clone(),
    )?;
    Ok(instr)
}

#[test]
fn sell_blocks_into_payables_and_cannot_be_resold() {
    let engine = SettlementEngine::default();
    let mut h = DematHoldings::new();
    let id = inst("RELIANCE");
    h.add_free(id.clone(), Quantity::from_u64(100));

    execute_sell(&engine, &mut h, "T1", 40).unwrap();
    assert_eq!(h.free_holdings(&id), Quantity::from_u64(60));
    assert_eq!(h.payable_holdings(&id), Decimal::from(40));
    assert_eq!(h.unsettled_payables.len(), 1);

    // The blocked 40 cannot be sold again: only 60 free remain.
    assert!(execute_sell(&engine, &mut h, "T2", 61).is_err());
    execute_sell(&engine, &mut h, "T3", 60).unwrap();
    assert_eq!(h.free_holdings(&id), Quantity::ZERO);
    assert!(execute_sell(&engine, &mut h, "T4", 1).is_err());
}

#[test]
fn t_plus_one_settlement_releases_from_payables_not_free() {
    let engine = SettlementEngine::default();
    let mut h = DematHoldings::new();
    let id = inst("RELIANCE");
    h.add_free(id.clone(), Quantity::from_u64(100));

    let instr = execute_sell(&engine, &mut h, "T1", 40).unwrap();
    assert!(instr.settle_date > instr.trade_date);

    // Before the settle date nothing is released.
    let before = instr.settle_date - chrono::Duration::days(1);
    let r = engine.process_settlements(&mut h, std::slice::from_ref(&instr), before);
    assert_eq!(r.settled_count, 0);
    assert_eq!(h.payable_holdings(&id), Decimal::from(40));

    let r = engine.process_settlements(&mut h, std::slice::from_ref(&instr), instr.settle_date);
    assert!(r.is_successful());
    assert_eq!(r.settled_count, 1);
    assert!(h.unsettled_payables.is_empty());
    // Free was already debited at trade time; settlement does not debit it again.
    assert_eq!(h.free_holdings(&id), Quantity::from_u64(60));
}

#[test]
fn oversell_is_refused_with_typed_error_and_changes_nothing() {
    let engine = SettlementEngine::default();
    let mut h = DematHoldings::new();
    let id = inst("RELIANCE");
    h.add_free(id.clone(), Quantity::from_u64(10));

    let err = execute_sell(&engine, &mut h, "T1", 11).unwrap_err();
    assert!(
        matches!(err, DematError::InsufficientFree { .. }),
        "{err:?}"
    );
    assert_eq!(h.free_holdings(&id), Quantity::from_u64(10));
    assert!(h.unsettled_payables.is_empty());
}

#[test]
fn settling_unknown_payable_fails_typed() {
    let mut h = DematHoldings::new();
    let err = h
        .settle_payable(&inst("RELIANCE"), Quantity::from_u64(1), "NOPE")
        .unwrap_err();
    assert!(matches!(err, DematError::NoSuchPayable { .. }));
}

fn order(id: u128) -> OrderRecord {
    let now = Utc.with_ymd_and_hms(2026, 1, 5, 4, 0, 0).unwrap();
    OrderRecord {
        client_order_id: ClientOrderId::from_uuid(uuid::Uuid::from_u128(id)),
        broker_order_id: None,
        algo_id: None,
        account_id: AccountId::new("A1"),
        instrument: inst("RELIANCE"),
        side: OrderSide::Buy,
        order_type: OrderType::Limit(Price::from_rupees("100.00").unwrap()),
        time_in_force: TimeInForce::Day,
        price: Some(Price::from_rupees("100.00").unwrap()),
        quantity: Quantity::from_u64(10),
        filled_quantity: Quantity::from_u64(0),
        avg_fill_price: None,
        status: OrderStatus::New,
        created_at: now,
        updated_at: now,
        product: None,
        variety: None,
        trigger_price: None,
    }
}

#[test]
fn arc_dyn_order_repository_shared_across_threads() {
    let repo: Arc<dyn OrderRepository> = Arc::new(InMemoryOrderRepository::new());
    let handles: Vec<_> = (1..=2u128)
        .map(|n| {
            let r = Arc::clone(&repo);
            std::thread::spawn(move || {
                for k in 0..50u128 {
                    r.save_order(&order(n * 1000 + k)).unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    for n in 1..=2u128 {
        for k in 0..50u128 {
            let id = ClientOrderId::from_uuid(uuid::Uuid::from_u128(n * 1000 + k));
            assert!(repo.get_order(&id).unwrap().is_some());
        }
    }
}

#[test]
fn get_balance_isolates_accounts_sharing_a_code() {
    let repo = InMemoryLedgerRepository::new(Currency::Inr);
    let cash = AccountCode::new(AccountCode::CASH_AT_BROKER);
    let cap = AccountCode::new(AccountCode::OPENING_CAPITAL);
    let legs = |c: &AccountCode, n: i64| BTreeMap::from([(c.clone(), Decimal::from(n))]);
    let at = Utc.with_ymd_and_hms(2026, 2, 20, 9, 15, 0).unwrap();
    let tx = |id: &str, n: i64| {
        Transaction::try_new(id, at, legs(&cash, n), legs(&cap, n), "deposit").unwrap()
    };
    let a = AccountId::new("A");
    let b = AccountId::new("B");
    repo.post_entry(&a, &tx("TX_A", 100)).unwrap();
    repo.post_entry(&b, &tx("TX_B", 250)).unwrap();

    assert_eq!(
        repo.get_balance(&a, &cash).unwrap().amount(),
        Decimal::from(100)
    );
    assert_eq!(
        repo.get_balance(&b, &cash).unwrap().amount(),
        Decimal::from(250)
    );
    assert_eq!(
        repo.get_balance(&AccountId::new("C"), &cash)
            .unwrap()
            .amount(),
        Decimal::ZERO
    );
}

fn portfolio_with(cash: i64, side: PositionSide, qty: u64, entry: &str) -> Portfolio {
    let mut state = PortfolioState::new(Currency::Inr);
    let mut acc = AccountState::new(Currency::Inr, vec![]);
    acc.cash = Money::inr(Decimal::from(cash));
    acc.positions.push(HeldPosition::new(
        inst("INFY"),
        side,
        Quantity::from_u64(qty),
        Price::from_rupees(entry).unwrap(),
        NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
    ));
    state.accounts.insert("MAIN".to_string(), acc);
    Portfolio::with_limits(state, Decimal::from(4), Decimal::new(25, 2))
}

#[test]
fn short_position_subtracts_from_equity_at_cost() {
    // Cash 500k, short 100 @ 1500 (liability 150k): equity 350k, concentration 25% = 87.5k.
    let p = portfolio_with(500_000, PositionSide::Short, 100, "1500.00");
    let b = evaluate_risk_budget(&p, Decimal::new(1, 2));
    assert_eq!(
        b.max_position_notional.unwrap().amount(),
        Decimal::new(875_000, 1)
    );
}

#[test]
fn marked_valuation_uses_marks_and_errors_on_missing() {
    let p = portfolio_with(500_000, PositionSide::Long, 100, "1500.00");
    let mut marks = HashMap::new();
    marks.insert(inst("INFY"), Price::from_rupees("2000.00").unwrap());
    // Equity = 500k + 200k = 700k; 25% = 175k.
    let b = evaluate_risk_budget_marked(&p, Decimal::new(1, 2), &marks).unwrap();
    assert_eq!(
        b.max_position_notional.unwrap().amount(),
        Decimal::from(175_000)
    );

    // Short marked up: equity = 500k - 200k = 300k; 25% = 75k.
    let s = portfolio_with(500_000, PositionSide::Short, 100, "1500.00");
    let b = evaluate_risk_budget_marked(&s, Decimal::new(1, 2), &marks).unwrap();
    assert_eq!(
        b.max_position_notional.unwrap().amount(),
        Decimal::from(75_000)
    );

    let err = evaluate_risk_budget_marked(&p, Decimal::new(1, 2), &HashMap::new()).unwrap_err();
    assert!(matches!(err, DomainError::NotFound(_)));
}
