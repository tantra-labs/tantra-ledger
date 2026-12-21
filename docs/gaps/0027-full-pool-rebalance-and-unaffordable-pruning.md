# Gap 0027: Discrete Full-Pool Equal-Weight Rebalancer, Unaffordable First-SIP Pruning, and Partial-Listing Tolerance

- **Severity**: medium
- **Status**: open
- **Area**: `crates/tantra-ledger/src/allocation/cashflow_mpo.rs`, `crates/tantra-ledger/src/sizing.rs`
- **Upstream**: `tantra-core` gap `0014`
- **Consumers**: `tantra-runtime` (gap `0056`), `tantra-ui` (gap `0015`), `tantra-ui-web` (gap `0093`)

## Problem

`multi_period_cashflow_optimize` (`crates/tantra-ledger/src/allocation/cashflow_mpo.rs`) is intentionally a **buy-only** ("anti-accumulation") SIP allocator over pre-materialized `CashFlowMpoStep` forecasts:
1. **No Sells-Before-Buys Full-Pool Rebalancing**: It never trims overweight winners to fund underweight laggards (`qty[s] > floor(per_stock_target / price[s])`), whereas portfolio equal-weight rebalancing (`rebalance_equal_weight_lot_pool` in `tantra-strategies/tantra_strategies/sdk/sizing.py`) pools `cash + sip_budget + sum(held * price)`, executes whole-share sells first (net of `FeeSchedulePort` delivery charges), and then executes whole-share buys ordered by largest rupee shortfall.
2. **No `--ignore-unaffordable` First-Tranche Pruning**: When a retail SIP budget (`lots * sum(prices)` or fixed SIP) divides across a 30-stock universe (`per_stock_target = (cash + sip_1) / N`), high-ticket stocks (`price > per_stock_target`, e.g., `BSE`, `EICHERMOT`, `MCX`, `POLYCAB`, `POWERINDIA` at 2 lots in Alpha-30) cannot be bought in whole shares on SIP #1 and create persistent cash drag unless permanently pruned from the active basket on the first allocation.
3. **No Partial-Listing / Late-IPO Tolerance**: `cashflow_mpo` errors if any universe instrument lacks a price on an early step, whereas real index universes include symbols that list mid-horizon (e.g., `GVT&D` in Alpha-30) and should enter the equal-weight denominator on the first session they trade.
4. **No Greedy Residual Cash Sweep**: Optional 1-share iterative sweep of leftover cash into the most underweight affordable stock (`sweep_residual`).

## Required Changes

1. Add a pure, zero-I/O, zero-clock, exact-`Decimal` module `crates/tantra-ledger/src/allocation/lot_rebalance.rs` exposing:
   - `rebalance_equal_weight_lot_pool(...) -> Result<EqualWeightRebalancePlan, AllocationError>` using `&dyn FeeSchedulePort` for exact buy/sell delivery fee reservation, sells-before-buys execution ordering, largest-shortfall-first buy ordering, and optional `sweep_residual`.
   - First-allocation `prune_unaffordable_first_tranche(...)` returning `(active_universe, ignored_unaffordable)` when `ignore_unaffordable` is enabled.
   - Multi-session `simulate_equal_weight_lot_sip(...)` tolerating late listings (`missing_on_step` excluded from that session's target denominator without failing the run) and returning equity curve, rebalance diffs, final holdings, `ignored_unaffordable`, `never_held`, and `xirr`/`twrr` metrics.
2. Compile cleanly on `wasm32-unknown-unknown` and add `tests/lot_rebalance_tests.rs` + `proptest` invariants (non-negative cash, whole-share quantities, conservation of cash + market value + fees).

## Done

- Slice 1 (`3cfa93f`): `rebalance_equal_weight_lot_pool`, `prune_unaffordable_first_tranche` in `crates/tantra-ledger/src/allocation/lot_rebalance.rs`.
- Slice 2: `simulate_equal_weight_lot_sip` over caller-supplied dated `LotSipSession`s (late listings tolerated, first-session pruning, equity curve, `xirr`/`twrr`); fixed `target_quantities` to report post-trade quantities. Tests: `tests/allocation_lot_rebalance_tests.rs` (15, incl. proptests).

- Slice 3 (2026-12-21): serde `Serialize`/`Deserialize` on `RebalanceConfig`, `EqualWeightRebalancePlan`, `LotSip*` types (decimals string-wire, instrument maps as `{instrument,value}` arrays) so `tantra-ui` 0015 wasm bindings and `tantra-ffi` can cross JSON; test `lot_sip_types_round_trip_through_json`.

## Remaining

1. Holdings absent from a session's prices are valued at zero in that session's equity point (documented limitation); carry last known price or flag it.
2. `never_held` means "zero quantity at end", not "ever held"; add an ever-held set if consumers need it.
3. Consumers build `LotSipSession`s from core 0014 schedules (`rebalance_after_sip` cashless sessions): runtime 0056, ui 0015, ui-web 0093. Close once they land.
