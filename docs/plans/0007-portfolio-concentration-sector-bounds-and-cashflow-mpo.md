# Plan 0007: Portfolio Concentration Delta, Sector Bounds, Cash-Flow Discrete MPO & Exact-Decimal `XIRR`

**Status**: Proposed (Planning-Only — No Code Landed)
**Date**: 2026-11-28
**Target Scope**: `tantra-ledger-allocation`, `tantra-ledger-performance`, `tantra-ledger-portfolio`
**Master Plan**: [`docs/plans/0024-autonomous-portfolio-aware-verifiable-research-platform.md`](../../../docs/plans/0024-autonomous-portfolio-aware-verifiable-research-platform.md)

## 0. Executive Summary & Objective

Extend Tier-L1 `tantra-ledger` so autonomous investment (`₹1,00,000`) and recurring savings (`₹10,000/mo × 24m`) research is conditioned on the caller's existing portfolio holdings, enforces sector/asset-class diversification bounds (`Constraint::GroupBounds`), computes before/after single-point accumulation and Euler risk attribution (`ConcentrationDelta`, retiring the TypeScript duplicate in `tantra-ui-web/src/lib/portfolio-risk-math.ts`), optimizes periodic discrete share purchases with carry-forward cash, and computes exact-`Decimal` money-weighted return (`XIRR` / `MWRR`) alongside `TWRR`.

## 1. Context & Gaps Covered

- [`docs/gaps/0023-sector-bounds-and-incremental-concentration-delta.md`](../gaps/0023-sector-bounds-and-incremental-concentration-delta.md) — `Constraint::GroupBounds`, HHI, effective-$N$, marginal correlation, Euler variance risk shares, and incremental `PortfolioImpactDelta` over held positions.
- [`docs/gaps/0024-cashflow-aware-discrete-mpo-and-xirr-metrics.md`](../gaps/0024-cashflow-aware-discrete-mpo-and-xirr-metrics.md) — `multi_period_cashflow_optimize` (periodic deposits + `allocate_discrete` + carry-forward cash + `FeeSchedulePort`), `mpo.rs::ordered_bounds` deduplication, and Newton/bisection `Decimal` `xirr` in `tantra-ledger-performance`.

## 2. Component Specifications & Phases

### Phase A — Concentration Analytics & Sector/Group Bounds (`gap 0023`)
1. `tantra-ledger-allocation/src/concentration.rs`:
   - Pure `Decimal` `compute_concentration_snapshot` & `compute_impact_delta(current: &PortfolioState, proposed_trades: &[DiscreteOrder], classifications: &BTreeMap<InstrumentId, Classification>, cov: Option<&CovarianceMatrix>) -> PortfolioImpactDelta`:
     - Computes HHI ($\sum w_i^2$), $N_{\text{eff}} = 1 / \text{HHI}$, single-name & `Sector`/`AssetClass` weights, Euler component variance shares ($w_i (\Sigma w)_i / (w^\top \Sigma w)$), and flags single-point accumulation when adding to an already overweight symbol/sector.
2. `tantra-ledger-allocation/src/lib.rs`:
   - Add `Constraint::GroupBounds { group_name: String, members: BTreeSet<InstrumentId>, min: Decimal, max: Decimal }` enforced in `project_group_box_simplex` (Dykstra alternating projections in exact `Decimal`).

### Phase B — Cash-Flow Discrete MPO, `mpo.rs` Dedup & Exact-Decimal `XIRR` (`gap 0024`)
1. Deduplicate `tantra-ledger-allocation/src/mpo.rs::ordered_bounds` and `src/lib.rs::prepare_input` into a single `prepare_constraints` module.
2. Add `multi_period_cashflow_optimize(schedule: &CashFlowSchedule, initial_state: &PortfolioState, step_forecasts: &[CashFlowMpoStep], fee_port: &dyn FeeSchedulePort) -> Result<CashFlowMpoPlan, AllocationError>`:
   - At each scheduled contribution date, adds `periodic_amount` to carry-forward residual cash, solves target weights respecting `GroupBounds` and anti-accumulation caps over existing + new holdings, rounds via `allocate_discrete` net of `FeeSchedulePort` charges, and carries unallocated rupee remainder to the next period.
3. `tantra-ledger-performance/src/xirr.rs`:
   - Add `xirr(flows: &[(NaiveDate, Money)], terminal_value: (NaiveDate, Money)) -> Result<Decimal, MetricsError>` using bracketed bisection + damped Newton-Raphson in `Decimal` (`wasm32-unknown-unknown` clean, zero floats, `proptest` NPV-zero verification).
