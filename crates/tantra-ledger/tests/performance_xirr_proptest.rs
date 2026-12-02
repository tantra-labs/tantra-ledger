//! Plan 0007 / gap 0024 — XIRR property test (integer-only generation).

use chrono::{Days, NaiveDate};
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_ledger::performance::{Money, xirr, xnpv};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn xirr_zeroes_xnpv(
        deposits in proptest::collection::vec(1_000i64..=50_000, 1..=36),
        mult in 50i64..=300,
    ) {
        let mut flows = Vec::new();
        let mut total = Decimal::ZERO;
        let mut last = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        for (i, amt) in deposits.iter().enumerate() {
            let i = i as u32;
            last = NaiveDate::from_ymd_opt(2026 + (i / 12) as i32, 1 + i % 12, 5).unwrap();
            let a = Decimal::from(*amt);
            total += a;
            flows.push((last, Money::inr(a)));
        }
        // 365 days after the last deposit keeps the annualized rate inside the
        // supported bracket even for a single deposit at a 3x multiple.
        let terminal = (last + Days::new(365), Money::inr(total * Decimal::from(mult) / Decimal::from(100)));
        let r = xirr(&flows, terminal);
        prop_assert!(r.is_ok(), "{:?}", r);
        let r = r.unwrap();
        let npv = xnpv(r, &flows, terminal).unwrap();
        prop_assert!(npv.abs() <= total * Decimal::new(1, 6), "npv {} total {}", npv, total);
    }
}
