# HANDOFF — tantra-ledger

**Status**: Plan 0007 (root plan 0024 Phase 1, L1) implemented 2026-11-28 —
gaps 0023–0024 closed. Open: plan 0006 (design review, gaps 0015–0022).
**Repo**: `tantra-ledger` · **Branch**: `main`

## Phase / Slice Status

- **Plan 0007** (2026-11-28): `ebe0c4f` GroupBounds + shared `constraints`
  module + `concentration` delta; `95e7f15` cash-flow SIP MPO
  (`multi_period_cashflow_optimize`); `fe0d650` `xirr`/`xnpv`/`twrr_series`.
  Ledger workspace: 318 tests green, clippy `-D warnings` clean, `make prod`
  green, allocation + performance wasm32 clean.
- Earlier tracks (plans 0001–0005, MPO gap 0013): see the plan/gap indexes
  under `docs/` and git history.

## Decisions & Discoveries

- `AllocationError` and `MetricsError` are matched exhaustively in
  `tantra-agent-mcp` / `tantra-runtime-api-rest`: never add variants. Plan 0007
  maps fee-port failures to `AllocationError::InvalidArgument` and adds a new
  `XirrError` instead.
- Euler risk shares live in the ledger-local `ConcentrationSnapshot`
  (`risk_shares`); L0 `PortfolioImpactDelta` has no field for them.
- `project_group_box_simplex`: disjoint groups use an exact nested water-fill;
  only overlapping groups use Dykstra, and `prepare_constraints` probes them
  and fails closed when they are jointly infeasible.
- Bounded mean-variance (`max_sharpe_box`) costs ~0.9 s per solve with any
  active box (pre-existing; ~1.7 s with groups). Fine for tests and per-SIP
  re-solves of RiskParity/HRP, but slow for interactive MCP mean-variance:
  candidate for a faster active-set solver.
- `xirr` bracket is `[-0.99, 256]`: extreme annualized rates (e.g. a 3× gain
  inside a month) return `NotBracketed` by design.

## Immediate Next Step

- Downstream consumers of plan 0007 (root plan 0024 Phase 2+):
  `tantra-agent`/`tantra-runtime` wire `compute_impact_delta`,
  `multi_period_cashflow_optimize` and `xirr` into MCP/REST; `tantra-ui-web`
  gap 0090 retires `src/lib/portfolio-risk-math.ts`; `tantra-market` plan 0007
  supplies the concrete `FeeSchedulePort`.
- Within this repo: plan 0006 (gaps 0015–0022).

## Operating Invariants

- Canonical profile `prod`: `cargo build/check/test --profile prod`.
- Tests live in `tests/` parallel to `src/`; no in-file `#[test]` blocks.
- Zero-I/O, zero floats (`rust_decimal::Decimal`), caller-injected timestamps —
  no `Utc::now()` in `crates/*/src/`; checked Decimal arithmetic on
  caller-supplied magnitudes.
- `cargo fmt --check`, `cargo clippy --workspace --all-targets --profile prod -- -D warnings`,
  `cargo test --workspace --profile prod` green.
