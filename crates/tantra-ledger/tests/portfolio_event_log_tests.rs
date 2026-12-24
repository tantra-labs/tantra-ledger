//! Portfolio event log, serde and versioned snapshot/restore (gap 0019).

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::str::FromStr;
use tantra_core::{AccountId, Exchange};
use tantra_ledger::portfolio::{
    CalendarSnapshot, ClearingCalendar, CorporateAction, Currency, DematHoldings, DematSnapshot,
    InstrumentId, Money, OrderSide, PORTFOLIO_SNAPSHOT_SCHEMA_VERSION, PortfolioEvent,
    PortfolioLogError, PortfolioState, PositionSide, Price, Quantity, TaxLot,
};

fn ts(sec: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + sec, 0).unwrap()
}
fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}
fn rel() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap()
}
fn tcs() -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, "TCS").unwrap()
}
fn lot(id: &str, inst: InstrumentId, qty: u64, px: &str) -> TaxLot {
    TaxLot {
        lot_id: id.into(),
        account_id: AccountId::new("a1"),
        instrument: inst,
        side: PositionSide::Long,
        entry_price: Price::from_rupees(px).unwrap(),
        quantity: Quantity::from_u64(qty),
        remaining_quantity: Quantity::from_u64(qty),
        entry_date: date(2026, 1, 2),
        created_at: ts(0),
        cost_basis: tantra_core::Money::notional(
            Price::from_rupees(px).unwrap(),
            Quantity::from_u64(qty),
            tantra_core::Currency::Inr,
        ),
    }
}
fn split() -> CorporateAction {
    CorporateAction::Split {
        instrument: rel(),
        ratio_numerator: 2,
        ratio_denominator: 1,
        ex_date: date(2026, 3, 1),
    }
}
fn events() -> Vec<PortfolioEvent> {
    vec![
        PortfolioEvent::AccountOpened {
            account_id: "a1".into(),
            currency: Currency::Inr,
        },
        PortfolioEvent::CashAdjusted {
            account_id: "a1".into(),
            delta: Money::inr(Decimal::from(100_000)),
            timestamp: ts(1),
        },
        PortfolioEvent::OrderFillApplied {
            account_id: "a1".into(),
            instrument: tcs(),
            side: OrderSide::Buy,
            quantity: Quantity::from_u64(5),
            price: Price::from_rupees("3500").unwrap(),
            fee: Money::inr(Decimal::from_str("12.5").unwrap()),
            timestamp: ts(2),
        },
        PortfolioEvent::LotRecorded {
            account_id: "a1".into(),
            lot: lot("L1", rel(), 10, "2500"),
        },
        PortfolioEvent::PositionFillApplied {
            account_id: "a1".into(),
            instrument: tcs(),
            side: OrderSide::Sell,
            quantity: Quantity::from_u64(2),
            price: Price::from_rupees("3600").unwrap(),
            timestamp: ts(3),
        },
        PortfolioEvent::CorporateActionApplied {
            account_id: "a1".into(),
            action: split(),
            as_of: date(2026, 4, 1),
        },
    ]
}
fn built() -> PortfolioState {
    PortfolioState::from_events(Currency::Inr, events()).unwrap()
}

#[test]
fn serde_round_trip_each_aggregate() {
    let st = built();
    let j = serde_json::to_string(&st).unwrap();
    assert_eq!(serde_json::from_str::<PortfolioState>(&j).unwrap(), st);
    let acct = st.accounts["a1"].clone();
    let j = serde_json::to_string(&acct).unwrap();
    assert_eq!(serde_json::from_str::<_>(&j).ok(), Some(acct.clone()));
    let pos = acct.positions[0].clone();
    let j = serde_json::to_string(&pos).unwrap();
    assert_eq!(
        serde_json::from_str::<tantra_ledger::portfolio::HeldPosition>(&j).unwrap(),
        pos
    );
    for e in events() {
        let j = serde_json::to_string(&e).unwrap();
        assert_eq!(serde_json::from_str::<PortfolioEvent>(&j).unwrap(), e);
    }
    let (cal, dm) = (calendar(), demat());
    let j = serde_json::to_string(&cal).unwrap();
    assert_eq!(serde_json::from_str::<ClearingCalendar>(&j).unwrap(), cal);
    let j = serde_json::to_string(&dm).unwrap();
    assert_eq!(serde_json::from_str::<DematHoldings>(&j).unwrap(), dm);
}

fn calendar() -> ClearingCalendar {
    ClearingCalendar::with_holidays(&[date(2026, 1, 26), date(2025, 12, 25), date(2026, 8, 15)])
}
fn demat() -> DematHoldings {
    let mut d = DematHoldings::new();
    d.add_free(rel(), Quantity::from_u64(10));
    d.add_free(tcs(), Quantity::from_u64(4));
    d
}

#[test]
fn snapshot_restore_round_trip() {
    let st = built();
    assert_eq!(PortfolioState::restore(st.to_snapshot()).unwrap(), st);
    let (cal, dm) = (calendar(), demat());
    let r = ClearingCalendar::restore(cal.to_snapshot()).unwrap();
    assert_eq!(r.to_snapshot(), cal.to_snapshot());
    assert_eq!(DematHoldings::restore(dm.to_snapshot()).unwrap(), dm);
    assert_eq!(dm.to_snapshot(), demat().to_snapshot(), "deterministic");
}

#[test]
fn unsupported_schema_version_rejected() {
    let mut s = built().to_snapshot();
    s.schema_version = PORTFOLIO_SNAPSHOT_SCHEMA_VERSION + 1;
    assert!(matches!(
        PortfolioState::restore(s),
        Err(PortfolioLogError::UnsupportedSchemaVersion { .. })
    ));
    let mut d: DematSnapshot = demat().to_snapshot();
    d.schema_version = 99;
    assert!(DematHoldings::restore(d).is_err());
    let mut c: CalendarSnapshot = calendar().to_snapshot();
    c.schema_version = 99;
    assert!(ClearingCalendar::restore(c).is_err());
}

#[test]
fn replay_errors_carry_index() {
    let mut ev = events();
    ev.insert(
        1,
        PortfolioEvent::LotRecorded {
            account_id: "nope".into(),
            lot: lot("X", rel(), 1, "1"),
        },
    );
    match PortfolioState::from_events(Currency::Inr, ev) {
        Err(PortfolioLogError::Replay { index, cause }) => {
            assert_eq!(index, 1);
            assert!(matches!(*cause, PortfolioLogError::UnknownAccount(_)));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn corporate_action_replay_is_idempotent() {
    let once = built();
    let mut twice = once.clone();
    twice
        .apply(&PortfolioEvent::CorporateActionApplied {
            account_id: "a1".into(),
            action: split(),
            as_of: date(2026, 4, 1),
        })
        .unwrap();
    assert_eq!(once, twice);
    assert_eq!(once.accounts["a1"].applied_corporate_actions.len(), 1);
}

#[test]
fn golden_vector_v1() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/golden/portfolio_event_log_v1.json"
    );
    let snap = built().to_snapshot();
    let current = serde_json::json!({ "events": events(), "snapshot": snap });
    if std::env::var("UPDATE_GOLDEN").is_ok() {
        std::fs::write(path, serde_json::to_string_pretty(&current).unwrap()).unwrap();
    }
    let golden: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(golden, current);
    let evs: Vec<PortfolioEvent> = serde_json::from_value(golden["events"].clone()).unwrap();
    assert_eq!(
        built(),
        PortfolioState::from_events(Currency::Inr, evs).unwrap()
    );
}

proptest! {
    #[test]
    fn prop_from_events_equals_incremental(
        fills in proptest::collection::vec((any::<bool>(), 1u64..50, 100u64..5000, 0i64..100), 0..20)
    ) {
        let mut evs = vec![PortfolioEvent::AccountOpened { account_id: "a1".into(), currency: Currency::Inr }];
        for (buy, q, px, t) in fills {
            evs.push(PortfolioEvent::PositionFillApplied {
                account_id: "a1".into(),
                instrument: rel(),
                side: if buy { OrderSide::Buy } else { OrderSide::Sell },
                quantity: Quantity::from_u64(q),
                price: Price::from_rupees(&px.to_string()).unwrap(),
                timestamp: ts(t),
            });
        }
        let mut inc = PortfolioState::new(Currency::Inr);
        for e in &evs { inc.apply(e).unwrap(); }
        let replayed = PortfolioState::from_events(Currency::Inr, evs).unwrap();
        prop_assert_eq!(&inc, &replayed);
        prop_assert_eq!(PortfolioState::restore(inc.to_snapshot()).unwrap(), inc);
    }
}
