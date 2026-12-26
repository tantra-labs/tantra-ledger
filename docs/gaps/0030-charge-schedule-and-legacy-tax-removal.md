# 0030 — Effective-dated `ChargeSchedule`, retire legacy floor-rounded `TaxCalculator` methods, and `Decimal` `pass_rate`

- **Severity**: medium
- **Source**: Remaining R3/R4 items from retired `tantra-ledger` plan `0006`

## Gap

1. `crates/tantra-ledger/src/journal/mod.rs` still exposes legacy floor-rounded `TaxCalculator::{stt, GST, stamp_duty, sebi_turnover_charges}` alongside canonical `TaxCalculator::compute_charges`.
2. Statutory rates are literal constants with no effective-dated `ChargeSchedule { effective_from, rates }` or `BrokeragePlan`.
3. `ContractNoteBatchReport::pass_rate(&self) -> f64` (`crates/tantra-ledger/src/journal/contract_notes.rs:357`) returns `f64` instead of `Decimal`.

## Exit Criteria

- `ChargeSchedule` with effective dates and `BrokeragePlan`; legacy floor-rounded `TaxCalculator` methods removed after test fixtures migrate.
- `pass_rate(&self) -> Decimal`.
