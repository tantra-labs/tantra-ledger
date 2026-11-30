# 0026 — Cash-flow MPO inputs and plan have no serde contract

**Status**: open
**Severity**: medium
**Area**: `tantra-ledger-allocation` (`cashflow_mpo.rs`, `lib.rs`)
**Consumer**: `tantra-ffi` plan 0006 / gap 0012 (Python wheel), `tantra-runtime` (MCP / REST exposure)

## What's missing

`multi_period_cashflow_optimize(schedule, calendar, initial, step_forecasts, fee_port, config)`
takes `HeldBook`, `&[CashFlowMpoStep]` and `CashFlowMpoConfig`, and returns `CashFlowMpoPlan`.
None of these types derive `Serialize` / `Deserialize` / `JsonSchema`. The nested types
(`Covariance`, `AllocationObjective`, `Constraint`, `PlannedBuy`, `CashFlowMpoPeriod`) don't
either, so no boundary can carry the call without a hand-written mirror DTO. The single-source
DTO rule forbids those mirrors. The `TradingCalendar` argument also has no data form: the
caller has to build a calendar object.

As a result, the `tantra` Python wheel binds `xirr`, fees, sizing and the options and
concentration gates (`tantra-ffi/crates/tantra-ffi-py/src/research.rs`), but not
`multi_period_cashflow_optimize`.

## Why

The optimizer landed in plan 0007 (`fe0d650`) as a pure in-process API for
`tantra-runtime-backtest`. No serialized consumer existed at the time.

## How to close it

1. Derive `Serialize`, `Deserialize` and `JsonSchema` (`deny_unknown_fields` on inputs) for
   `HeldBook`, `CashFlowMpoStep`, `CashFlowMpoConfig`, `CashFlowMpoPlan`, `CashFlowMpoPeriod`,
   `PlannedBuy`, `AllocationObjective`, `Constraint` and `Covariance`, keeping `Decimal` as
   strings. Validate `Covariance` (square, symmetric, universe-aligned) in a `try_from`.
2. Add a calendar-free entry point, or a serde calendar spec (weekends plus an explicit
   holiday list), so callers don't need a `dyn TradingCalendar`.
3. Golden JSON round-trip tests in `crates/tantra-ledger-allocation/tests/`.
4. Then bind it in `tantra-ffi` `research.rs` as `multi_period_cashflow_optimize(request_json)`
   using the same JSON-in / JSON-out contract as the other research bindings.
