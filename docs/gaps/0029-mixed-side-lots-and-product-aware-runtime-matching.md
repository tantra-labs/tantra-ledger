# 0029 — Positions rebuilt from lots assume one side per instrument, so the runtime cannot match lots by product

**Status**: open (2026-12-25); ledger part done 2026-12-25 (item 1)
**Area**: `crates/tantra-ledger/src/portfolio.rs` (`AccountState::rebuild_positions_from_lots`) · **Severity**: medium
**Consumer**: `tantra-runtime` (`tantra-runtime-engine/src/actors/portfolio.rs`, `track_lots`) · **Root plan**: 0027 step 15

## What's stubbed or hardcoded

- `rebuild_positions_from_lots` (run after corporate actions) sums the remaining quantity of every lot of an instrument regardless of side and takes the side of the last lot. That is right only while all open lots of an instrument share one side.
- Product-blind FIFO (`match_lots_with_remainder`) keeps that true: a sell first closes long lots and only the remainder opens a short. Product-aware matching (`match_lots_for_product`, gap 0020) does not: a delivery long and an intraday short of the same instrument can both be open, and the next corporate action would rebuild a position of their sum.
- So the runtime's `track_lots` stays on product-blind matching. It records each lot's product and holding threshold (gap 0020, closed 2026-12-25), but an intraday sell still closes the oldest lot, delivery included, which can give that sale the delivery lot's tax treatment.

## Why

Tax buckets: an intraday (speculative) sell that consumes a delivery lot is reported with the delivery lot's entry date and threshold, and the delivery holding shrinks in the lot book.

## How to close it

1. ~~Ledger: rebuild positions from the net signed quantity per instrument~~ Done 2026-12-25: `rebuild_positions_from_lots` nets long minus short lots, takes the side, entry price and earliest open date of the net's side (flat keeps the side, quantity and price zero); tests `test_rebuild_positions_nets_long_and_short_lots_across_split`, `..._net_short_flips_existing_position`, `..._flat_net_is_zero_quantity`.
2. Runtime: `track_lots` switches to `match_lots_for_product(&lot_fill, fill.product)`; test that an intraday sell leaves a delivery lot untouched.
3. Runtime: the tax summary (`PortfolioActor::tax_summary`) uses `TaxSummary::from_fills` (position-level averages); build it from the matched lots (`TaxSummary::from_matched_lots`) so the lot classifications decide short or long term.

**Verification**: `cargo test -p tantra-ledger --profile prod --test portfolio_unit_tests`; runtime `cargo test -p tantra-runtime-engine --profile prod --test actors_portfolio_journal_tests`; `make prod` in both.
