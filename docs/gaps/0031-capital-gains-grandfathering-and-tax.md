# 0031 — Capital gains: grandfathering and tax liability not modelled

**Status**: open

## What's stubbed or hardcoded

- Pre-31-Jan-2018 grandfathering (fair-market-value cost step-up) is not modelled in `tantra-ledger::capital_gains`.
- Tax-liability estimates (rates, exemptions, set-off, surcharge) are not computed; only gross realized gains per financial year.
- `AccountState` in `tantra-ledger/crates/tantra-ledger/src/portfolio.rs` classifies long-term as `> 365 days`, which is wrong around leap years.

## Why

Plan 0036 phase 3 delivers FIFO realization, charge allocation, the 12-calendar-month term rule and FY summaries. Grandfathering needs historical FMV data and tax rules vary by year and asset class.

## How to close it

1. Add an FMV-at-31-Jan-2018 input and apply `cost = max(actual cost, min(FMV, sale value))` for eligible lots.
2. Add a rate table per FY and asset class with exemption/set-off and an estimate DTO.
3. Move `AccountState`'s term rule to `capital_gains::GainTerm::classify` and drop the `> 365` check.
