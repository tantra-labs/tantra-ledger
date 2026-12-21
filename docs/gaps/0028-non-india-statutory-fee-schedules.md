# 0028 — Non-India statutory fee schedules (US, UK, JP) not implemented

**Status**: open (2026-12-20)
**Severity**: medium
**Area**: `tantra-ledger` (`journal::tax_calculator`), `tantra-core` (`india_charges` / `FeeSchedulePort`)
**Consumer**: `tantra-runtime-backtest` (closed gap `0037`)

## What's missing

`TaxCalculator::compute_charges` only models Indian statutory charges (NSE/BSE/NFO/MCX/CDS: STT/CTT, SEBI turnover, exchange turnover, GST, stamp duty, DP charge). Non-Indian jurisdictions (`CountryCode::Us`, `CountryCode::Uk`, `CountryCode::Jp`) have no statutory fee schedule (`SEC Section 31`, `FINRA TAF`, UK SDRT/PTM levy, JP exchange/clearing fees).

Previously `tantra-runtime-backtest` silently mapped `Us | Uk | Jp` to `Exchange::Nse` and reported Indian taxes on foreign instruments. After closing `tantra-runtime` gap `0037`, `tantra-runtime-backtest` now fails closed with `BacktestError::UnsupportedJurisdiction` (`PortError::unavailable`) citing this gap.

## Why

Reporting Indian STT/GST/stamp duty for US, UK, or Japanese trades fabricates fee drag and misleads strategy promotion decisions (root gap `0012`).

## How to close it

1. Add per-jurisdiction exact-`Decimal` statutory fee schedules implementing `tantra_core::FeeSchedulePort` for `CountryCode::Us`, `CountryCode::Uk`, and `CountryCode::Jp` (with golden contract-note vectors and effective-date metadata).
2. Wire `tantra-runtime-backtest` to dispatch via `FeeSchedulePort` by `CountryCode` / `Exchange` instead of failing closed on non-India jurisdictions.

## Verify

Golden fee vectors per jurisdiction in `tantra-ledger/crates/tantra-ledger/tests/`; `cargo fmt --check`, `cargo clippy --workspace --all-targets --profile prod -- -D warnings`, `cargo test --workspace --profile prod`, `make prod`.
