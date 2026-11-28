# 0023 — Missing `Constraint::GroupBounds` (sector/asset caps) and incremental concentration/Euler-risk delta

**Status**: open
**Severity**: high
**Plan**: [`0007`](../plans/0007-portfolio-concentration-sector-bounds-and-cashflow-mpo.md) (root [`0024`](../../../docs/plans/0024-autonomous-portfolio-aware-verifiable-research-platform.md), root gap [`0030`](../../../docs/gaps/0030-portfolio-state-fragmentation-across-ui-runtime-ledger.md))

## What's missing or duplicated

1. **Box bounds only in `tantra-ledger-allocation`**: `Constraint` only supports per-asset `WeightBounds { min, max }` (`src/lib.rs`), with no `GroupBounds` to cap sector, industry, underlying, or asset-class weights when building diversified ₹1L lump-sum or ₹10k/mo SIP portfolios.
2. **No incremental `ConcentrationDelta` over existing holdings**: `PortfolioState` carries `current_weights`, `cash`, and `equity`, but nothing computes before-vs-after HHI, effective holdings ($N_{\text{eff}} = 1 / \text{HHI}$), sector exposure shifts, pairwise correlation to existing holdings, or single-point accumulation warnings.
3. **Duplicated in TypeScript (`tantra-ui-web/src/lib/portfolio-risk-math.ts`)**: `effectiveHoldingsCount` and `computeComponentRiskShares` (Euler variance attribution) were implemented in TypeScript for the Web UI only, leaving Rust agents/MCP/TUI without canonical risk-attribution math.

## Why

`tantra-ledger-allocation` Plans `0001` & `0003` solved standalone portfolio weight optimization from scratch rather than incremental portfolio-aware trade evaluation.

## How to close it

1. Add `Constraint::GroupBounds` and exact-`Decimal` Dykstra alternating simplex/group projection in `tantra-ledger-allocation` (`wasm32-unknown-unknown` clean).
2. Add `tantra-ledger-allocation::concentration::{compute_concentration_snapshot, compute_impact_delta}` producing L0 `PortfolioImpactDelta` (HHI, $N_{\text{eff}}$, sector weights, Euler risk shares, `AccumulationFlag`s), allowing `tantra-ui-web` (`gap 0090`) to retire `portfolio-risk-math.ts`.
3. Add `tests/concentration_delta_tests.rs` and `tests/group_bounds_proptest.rs`.
