//! Margin blocks, pledged collateral and MTF accounting (gap 0033 item 1).

use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::str::FromStr;
use tantra_core::{Exchange, InstrumentId, MarginBreakdown, Money, Price, Quantity};
use tantra_ledger::journal::{DoubleEntryLedger, LedgerSnapshot};
use tantra_ledger::{CollateralBook, LedgerError as E};

fn ts() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 4, 1, 9, 15, 0).unwrap()
}

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn inr(s: &str) -> Money {
    Money::inr(dec(s))
}

fn inst(s: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, s).unwrap()
}

fn margin(s: &str) -> MarginBreakdown {
    let z = Money::zero_inr();
    MarginBreakdown {
        initial: z,
        span: z,
        exposure: z,
        option_premium: z,
        hedge_benefit: z,
        final_required: inr(s),
    }
}

fn funded(amount: &str) -> DoubleEntryLedger {
    let mut l = DoubleEntryLedger::new();
    l.record_opening_capital("open", ts(), dec(amount)).unwrap();
    l
}

fn sound(l: &DoubleEntryLedger) {
    assert!(l.verify_double_entry_balance());
    assert!(l.verify_accounting_identity().is_ok());
}

#[test]
fn block_release_round_trip() {
    let mut l = funded("1000");
    l.block_margin("b1", &margin("400"), ts()).unwrap();
    sound(&l);
    assert_eq!(l.blocked_margin(), inr("400"));
    assert_eq!(l.free_cash(), inr("600"));
    l.release_margin("b1", ts()).unwrap();
    sound(&l);
    assert_eq!(l.blocked_margin(), inr("0"));
    assert_eq!(l.free_cash(), inr("1000"));
    assert!(l.margin_blocks().is_empty());
}

#[test]
fn block_refusals() {
    let mut l = funded("100");
    assert!(matches!(
        l.block_margin("b", &margin("101"), ts()),
        Err(E::InsufficientCash { .. })
    ));
    assert!(matches!(
        l.block_margin("b", &margin("0"), ts()),
        Err(E::InvalidAmount)
    ));
    l.block_margin("b", &margin("50"), ts()).unwrap();
    assert!(matches!(
        l.block_margin("b", &margin("10"), ts()),
        Err(E::DuplicateMarginBlock(_))
    ));
    assert!(matches!(
        l.release_margin("nope", ts()),
        Err(E::UnknownMarginBlock(_))
    ));
    sound(&l);
}

#[test]
fn open_block_cap_fails_closed() {
    let mut l = DoubleEntryLedger::with_max_transactions(3);
    l.record_opening_capital("open", ts(), dec("100")).unwrap();
    l.block_margin("a", &margin("1"), ts()).unwrap();
    l.block_margin("b", &margin("1"), ts()).unwrap();
    assert!(matches!(
        l.block_margin("c", &margin("1"), ts()),
        Err(E::CapacityExceeded { limit: 3 })
    ));
}

fn book_with(qty: u64, haircut: &str) -> CollateralBook {
    let mut b = CollateralBook::new();
    b.pledge(inst("INFY"), Quantity::from_u64(qty), dec(haircut))
        .unwrap();
    b
}

fn marks(p: u64) -> HashMap<InstrumentId, Price> {
    HashMap::from([(inst("INFY"), Price::from_u64(p))])
}

#[test]
fn collateral_value_applies_haircut() {
    let b = book_with(10, "0.25");
    assert_eq!(b.collateral_value(&marks(100)).unwrap(), inr("750"));
}

#[test]
fn sebi_fifty_fifty_cap() {
    let b = book_with(3, "0"); // 3 * 100 = 300
    let half = dec("0.5");
    assert_eq!(
        b.usable_margin(inr("100"), &marks(100), half).unwrap(),
        inr("200")
    );
    let small = book_with(1, "0.5"); // 50
    assert_eq!(
        small.usable_margin(inr("100"), &marks(100), half).unwrap(),
        inr("150")
    );
    assert!(matches!(
        b.usable_margin(inr("100"), &marks(100), dec("0")),
        Err(E::InvalidRatio)
    ));
}

#[test]
fn collateral_errors_and_unpledge() {
    let mut b = book_with(5, "0.1");
    assert!(matches!(
        b.collateral_value(&HashMap::new()),
        Err(E::MissingMark(_))
    ));
    assert!(matches!(
        b.unpledge(&inst("INFY"), Quantity::from_u64(6)),
        Err(E::ExceedsPledged(_))
    ));
    b.unpledge(&inst("INFY"), Quantity::from_u64(5)).unwrap();
    assert!(b.pledges().is_empty());
    assert!(matches!(
        b.pledge(inst("TCS"), Quantity::from_u64(1), dec("1.5")),
        Err(E::InvalidRatio)
    ));
}

#[test]
fn collateral_book_serde_round_trip() {
    let b = book_with(5, "0.1");
    let json = serde_json::to_string(&b).unwrap();
    assert_eq!(serde_json::from_str::<CollateralBook>(&json).unwrap(), b);
}

#[test]
fn mtf_fund_accrue_repay() {
    let mut l = funded("1000");
    l.record_mtf_funding(inr("100000"), ts()).unwrap();
    sound(&l);
    assert_eq!(
        l.accrue_mtf_interest(dec("0.12"), 30, ts()).unwrap(),
        inr("986.30")
    );
    sound(&l);
    assert_eq!(l.mtf_outstanding(), inr("100986.30"));
    assert!(matches!(
        l.repay_mtf(inr("100986.31"), ts()),
        Err(E::ExceedsMtfOutstanding { .. })
    ));
    l.repay_mtf(inr("100000"), ts()).unwrap();
    sound(&l);
    assert_eq!(l.mtf_outstanding(), inr("986.30"));
    l.repay_mtf(inr("986.30"), ts()).unwrap();
    sound(&l);
    assert_eq!(l.mtf_outstanding(), inr("0"));
    assert_eq!(
        l.accrue_mtf_interest(dec("0.12"), 30, ts()).unwrap(),
        inr("0")
    );
}

#[test]
fn repay_beyond_cash_refused() {
    let mut l = DoubleEntryLedger::new();
    l.record_mtf_funding(inr("100"), ts()).unwrap();
    l.block_margin("b", &margin("100"), ts()).unwrap();
    assert!(matches!(
        l.repay_mtf(inr("10"), ts()),
        Err(E::InsufficientCash { .. })
    ));
}

#[test]
fn snapshot_round_trip_keeps_blocks_and_old_snapshot_restores() {
    let mut l = funded("1000");
    l.block_margin("b1", &margin("300"), ts()).unwrap();
    l.block_margin("b2", &margin("200"), ts()).unwrap();
    l.release_margin("b2", ts()).unwrap();
    let snap = l.to_snapshot();
    let json = serde_json::to_string(&snap).unwrap();
    let restored =
        DoubleEntryLedger::restore(serde_json::from_str::<LedgerSnapshot>(&json).unwrap()).unwrap();
    assert_eq!(restored.margin_blocks(), l.margin_blocks());
    assert_eq!(restored.blocked_margin(), inr("300"));
    sound(&restored);

    // Old-format snapshot: only schema_version + transactions, no margin data.
    let old = funded("500").to_snapshot();
    let mut v: serde_json::Value = serde_json::to_value(&old).unwrap();
    v.as_object_mut().unwrap().remove("margin_blocks");
    let back = DoubleEntryLedger::restore(serde_json::from_value(v).unwrap()).unwrap();
    assert!(back.margin_blocks().is_empty());
    assert_eq!(back.free_cash(), inr("500"));
}
