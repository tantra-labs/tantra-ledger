# 0024 — Closed-book MPO lacks periodic cash-flow (`SIP`) discrete allocation, duplicates `ordered_bounds`, and lacks `XIRR`

**Status**: open
**Severity**: high
**Plan**: [`0007`](../plans/0007-portfolio-concentration-sector-bounds-and-cashflow-mpo.md) (root [`0024`](../../../docs/plans/0024-autonomous-portfolio-aware-verifiable-research-platform.md), root gap [`0032`](../../../docs/gaps/0032-missing-cashflow-sip-simulation-and-options-capital-suitability.md))

## What's missing or duplicated

1. **Closed-book assumption in `tantra-ledger-allocation/src/mpo.rs`**: `multi_period_optimize` assumes constant unit weights ($\sum w_i = 1$) with zero external cash deposits, continuous fractional weights rather than whole-lot `allocate_discrete` purchases, no carry-forward cash remainder between months, and quadratic `tc * turnover²` rather than exact `FeeSchedulePort` rupee fees.
2. **Code duplication inside `tantra-ledger-allocation`**: `src/mpo.rs::ordered_bounds` re-implements asset-ordering and `Constraint::WeightBounds` validation already performed in `src/lib.rs::prepare_input`.
3. **Missing `XIRR` (`MWRR`) in `tantra-ledger-performance`**: `PerformanceMetrics` (`crates/tantra-ledger-performance/src/metrics.rs`) computes closed-trade Sharpe/Sortino/profit-factor, not dated-cash-flow `XIRR`, which is essential when evaluating a `24 × ₹10,000` monthly savings plan where capital enters gradually over two years.

## Why

MPO (`gap 0013`) and `PerformanceMetrics` (`plan 0002`) targeted fixed-capital trading accounts rather than systematic monthly inflows + swing/core rebalancing.

## How to close it

1. Refactor `src/lib.rs::prepare_input` and `src/mpo.rs::ordered_bounds` into one shared `constraints.rs` helper.
2. Implement `multi_period_cashflow_optimize` in `tantra-ledger-allocation` accepting `CashFlowSchedule`, `PortfolioState`, `GroupBounds`, `allocate_discrete` lot sizes, and `&dyn FeeSchedulePort`, tracking carry-forward cash across every installment.
3. Implement exact-`Decimal` `xirr` and `twrr_series` in `tantra-ledger-performance/src/xirr.rs` with `proptest` verification that $\sum_k CF_k / (1 + r)^{\Delta t_k / 365} \approx 0$ within `1e-6`.
