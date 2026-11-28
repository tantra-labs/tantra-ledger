# 0025 — `concentration` rejects short positions (no signed / gross-exposure books)

**Status**: open

## What's stubbed or hardcoded

`tantra-ledger-allocation::concentration` (`BookValuation`, `check_book`, `apply_trades`,
`compute_concentration_snapshot`, `compute_impact_delta`) refuses any negative position value
(`"negative position value"`) and negative cash. A book that holds shorts, or is margin-financed,
cannot be summarized or impact-tested.

Consumer workaround: `tantra-runtime` plan 0014 slice A3b feeds `|market value|` (gross exposure)
into `compute_concentration_snapshot` for `GET /api/v2/portfolios/:id/risk`, and answers
`POST /api/v2/portfolios/:id/impact` with `422 short_impact_unsupported` when a proposed trade
touches a short-held instrument. `tantra-risk`'s `evaluate_concentration` already weights by
`|exposure|`, so the two L1 engines disagree on shorts today.

## Why

Plan 0007 (gap 0023) scoped the concentration math to long-only delivery books (UC1/UC3).

## How to close it

1. Make `BookValuation.positions` signed; weights over gross exposure `Σ|vᵢ|` (matching
   `tantra-risk::concentration_gate`), HHI / effective-N over gross shares.
2. `apply_trades`: a buy against a short reduces `|v|`; a sell can open or extend a short;
   cash may go negative only behind an explicit margin flag.
3. Property tests: long-only books produce byte-identical results to today; gross weights sum to 1.
4. Remove the `tantra-runtime` A3b workaround (`short_impact_unsupported`) and the `|value|` feed.
