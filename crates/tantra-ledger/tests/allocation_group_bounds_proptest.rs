//! Property tests for the group-constrained projection (gap 0023).

use proptest::prelude::*;
use rust_decimal::Decimal;
use std::collections::BTreeSet;
use tantra_core::Exchange;
use tantra_ledger::allocation::{
    Constraint, GROUP_TOLERANCE, InstrumentId, prepare_constraints, project_group_box_simplex,
};

const TOL: Decimal = Decimal::from_parts(1, 0, 0, false, 9);

fn instrument(i: usize) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, format!("S{i}")).unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn projection_satisfies_box_simplex_and_group(
        raw in proptest::collection::vec(-1000i64..1000, 2..=6),
        mask_seed in 1u32..63,
        max_pct in 5i64..=100,
    ) {
        let n = raw.len();
        let full = (1u32 << n) - 1;
        // Non-empty proper subset: the complement must absorb the remainder.
        let mask = 1 + (mask_seed % (full - 1));
        let ids: Vec<InstrumentId> = (0..n).map(instrument).collect();
        let members: BTreeSet<InstrumentId> = (0..n)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| ids[i].clone())
            .collect();
        prop_assume!(!members.is_empty());
        let max = Decimal::new(max_pct, 2);
        let cs = [Constraint::GroupBounds {
            group_name: "g".into(),
            members: members.clone(),
            min: Decimal::ZERO,
            max,
        }];
        let prepared = prepare_constraints(&cs, &ids).unwrap();
        let x: Vec<Decimal> = raw.iter().map(|v| Decimal::new(*v, 3)).collect();
        let w = project_group_box_simplex(&x, &prepared);

        let total: Decimal = w.iter().copied().sum();
        prop_assert!((total - Decimal::ONE).abs() <= TOL);
        for (wi, (lo, hi)) in w.iter().zip(&prepared.bounds) {
            prop_assert!(*wi >= *lo - TOL && *wi <= *hi + TOL);
        }
        let gs: Decimal = (0..n)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| w[i])
            .sum();
        prop_assert!(gs <= max + GROUP_TOLERANCE);
    }
}
