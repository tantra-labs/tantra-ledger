//! Optimistic concurrency on versioned repositories (gap 0019 slice D).

use chrono::{TimeZone, Utc};
use tantra_core::{
    AccountId, ClientOrderId, Currency, Exchange, InstrumentId, Money, OrderSide, OrderStatus,
    OrderType, Price, Quantity, TimeInForce,
};
use tantra_ledger::{
    AccountRecord, AccountRepository, DomainError, InMemoryAccountRepository,
    InMemoryOrderRepository, OrderRecord, OrderRepository,
};

fn order(id: u128, status: OrderStatus) -> OrderRecord {
    let now = Utc.with_ymd_and_hms(2026, 1, 5, 4, 0, 0).unwrap();
    OrderRecord {
        client_order_id: ClientOrderId::from_uuid(uuid::Uuid::from_u128(id)),
        broker_order_id: None,
        algo_id: None,
        account_id: AccountId::new("A1"),
        instrument: InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        side: OrderSide::Buy,
        order_type: OrderType::Limit(Price::from_rupees("100.00").unwrap()),
        time_in_force: TimeInForce::Day,
        price: Some(Price::from_rupees("100.00").unwrap()),
        quantity: Quantity::from_u64(10),
        filled_quantity: Quantity::from_u64(0),
        avg_fill_price: None,
        status,
        created_at: now,
        updated_at: now,
        product: None,
        variety: None,
        trigger_price: None,
    }
}

fn account(cash: &str) -> AccountRecord {
    AccountRecord {
        account_id: AccountId::new("A1"),
        algo_id: None,
        cash: Money::new(cash.parse().unwrap(), Currency::Inr),
        status: "active".into(),
        updated_at: Utc.with_ymd_and_hms(2026, 1, 5, 4, 0, 0).unwrap(),
    }
}

#[test]
fn order_version_starts_at_zero_and_increments() {
    let mut repo = InMemoryOrderRepository::new();
    let o = order(1, OrderStatus::New);
    assert_eq!(repo.order_version(&o.client_order_id).unwrap(), 0);
    assert_eq!(repo.save_order_expecting(&o, 0).unwrap(), 1);
    assert_eq!(repo.save_order_expecting(&o, 1).unwrap(), 2);
    assert_eq!(repo.order_version(&o.client_order_id).unwrap(), 2);
}

#[test]
fn stale_order_write_is_a_concurrency_conflict_and_leaves_state() {
    let mut repo = InMemoryOrderRepository::new();
    let o = order(1, OrderStatus::New);
    repo.save_order_expecting(&o, 0).unwrap();
    let newer = order(1, OrderStatus::Filled);
    repo.save_order_expecting(&newer, 1).unwrap();

    let stale = order(1, OrderStatus::Cancelled);
    let err = repo.save_order_expecting(&stale, 1).unwrap_err();
    assert!(
        matches!(err, DomainError::ConcurrencyConflict(_)),
        "{err:?}"
    );
    let got = repo.get_order(&o.client_order_id).unwrap().unwrap();
    assert_eq!(got.status, OrderStatus::Filled);
    assert_eq!(repo.order_version(&o.client_order_id).unwrap(), 2);
}

#[test]
fn creating_an_existing_order_with_expected_zero_conflicts() {
    let mut repo = InMemoryOrderRepository::new();
    let o = order(1, OrderStatus::New);
    repo.save_order_expecting(&o, 0).unwrap();
    assert!(matches!(
        repo.save_order_expecting(&o, 0),
        Err(DomainError::ConcurrencyConflict(_))
    ));
}

#[test]
fn unconditional_save_bumps_version() {
    let mut repo = InMemoryOrderRepository::new();
    let o = order(1, OrderStatus::New);
    repo.save_order(&o).unwrap();
    assert_eq!(repo.order_version(&o.client_order_id).unwrap(), 1);
    assert!(repo.save_order_expecting(&o, 0).is_err());
    assert_eq!(repo.save_order_expecting(&o, 1).unwrap(), 2);
}

#[test]
fn account_optimistic_concurrency() {
    let mut repo = InMemoryAccountRepository::new();
    let id = AccountId::new("A1");
    assert_eq!(repo.account_version(&id).unwrap(), 0);
    assert_eq!(repo.save_account_expecting(&account("10"), 0).unwrap(), 1);
    assert_eq!(repo.save_account_expecting(&account("20"), 1).unwrap(), 2);
    let err = repo.save_account_expecting(&account("30"), 1).unwrap_err();
    assert!(
        matches!(err, DomainError::ConcurrencyConflict(_)),
        "{err:?}"
    );
    assert_eq!(
        repo.get_account(&id).unwrap().unwrap().cash,
        Money::new("20".parse().unwrap(), Currency::Inr)
    );
}

#[test]
fn default_trait_impl_fails_explicitly_not_silently() {
    struct NoVersioning;
    impl AccountRepository for NoVersioning {
        fn get_account(&self, _: &AccountId) -> Result<Option<AccountRecord>, DomainError> {
            Ok(None)
        }
        fn save_account(&mut self, _: &AccountRecord) -> Result<(), DomainError> {
            Ok(())
        }
        fn list_accounts(&self) -> Result<Vec<AccountRecord>, DomainError> {
            Ok(vec![])
        }
    }
    let mut r = NoVersioning;
    assert!(matches!(
        r.save_account_expecting(&account("1"), 0),
        Err(DomainError::Storage(_))
    ));
    assert!(matches!(
        r.account_version(&AccountId::new("A1")),
        Err(DomainError::Storage(_))
    ));
}

#[test]
fn order_record_without_product_variety_trigger_still_deserializes() {
    let mut value = serde_json::to_value(order(1, OrderStatus::New)).unwrap();
    let obj = value.as_object_mut().unwrap();
    for key in ["product", "variety", "trigger_price"] {
        assert!(obj.remove(key).is_some(), "{key} serialized");
    }
    let old: OrderRecord = serde_json::from_value(value).expect("legacy record parses");
    assert_eq!(old.product, None);
    assert_eq!(old.variety, None);
    assert_eq!(old.trigger_price, None);
}
