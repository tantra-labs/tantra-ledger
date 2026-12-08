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

## Progress

Items 1-3 done (in `crates/tantra-ledger/src/allocation/cashflow_mpo.rs`; crate was consolidated, so the
paths above refer to the old crate name):

- `Serialize`/`Deserialize` on `HeldBook`, `CashFlowMpoStep`, `CashFlowMpoConfig` (inputs, `deny_unknown_fields`),
  `CashFlowMpoPlan`, `CashFlowMpoPeriod`, `PlannedBuy`; `deny_unknown_fields` added to `AllocationObjective`
  and `Constraint`. Decimals are strings. `InstrumentId` serializes as an object and cannot be a JSON map key,
  so every `InstrumentId`-keyed map (and `Covariance`) is a sorted array of `{ instrument, value }` entries;
  duplicate entries are rejected. `Covariance` stays a type alias.
- `validate_covariance(&Covariance, &[InstrumentId])` (square, universe-aligned, symmetric; typed
  `AllocationError::InvalidArgument`). It is not called automatically by the optimizer (behaviour unchanged);
  boundary callers should call it per step.
- `CalendarSpec { weekends: Vec<Weekday>, holidays: Vec<NaiveDate> }` plus `SpecCalendar` (IST offset, no
  sessions) and `multi_period_cashflow_optimize_spec(...)`, which delegates to the original function.
- Golden tests: `tests/allocation_cashflow_mpo_serde_tests.rs`, goldens
  `tests/golden/allocation_cashflow_mpo_{request,plan}_v1.json` (regenerate with `TANTRA_UPDATE_GOLDEN=1`).

Not done / caveats:

- `JsonSchema` was not derived: `schemars` is available, but `BlackLittermanViews` has a hand-written wire
  shape and the entry-array maps would need `schema_with` shims. File as a follow-up if the FFI/MCP layer needs schemas.
- Serde ignores extra fields on unit variants of internally tagged enums (e.g. `{"type":"risk_parity","x":1}`).

Remaining: item 4 (`tantra-ffi` `research.rs` binding `multi_period_cashflow_optimize(request_json)`).
