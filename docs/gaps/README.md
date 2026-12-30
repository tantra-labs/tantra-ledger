# Gap Index — `tantra-ledger`

Per workspace rule `.agents/rules/gap-tracking.md`:
- **Gaps** (`docs/gaps/XXXX-*.md`): individual missing features, stubs, or rule violations.
- **Plans** (`docs/plans/XXXX-*.md`): collections of gaps.
- Numbering is per-repo, sequential, never reused.

Dismantled from the former `docs/roadmap/` directory: every completed milestone
now lives in [`docs/design/`](../design/architecture.md) +
[`docs/design/implementation-record.md`](../design/implementation-record.md);
the remaining future work is enumerated below.

## Open Gaps

| # | Title | Severity | Status | Plan |
|---|---|---|---|---|
| [0028](0028-non-india-statutory-fee-schedules.md) | Non-India statutory fee schedules (US, UK, JP) not implemented | medium | open | consumer: `tantra-runtime-backtest` (closed gap 0037) |
| [0030](0030-charge-schedule-and-legacy-tax-removal.md) | Effective-dated `ChargeSchedule`, retire legacy floor-rounded `TaxCalculator` methods, and `Decimal` `pass_rate` | medium | open (2026-12-26) | root [0027](../../../docs/plans/0027-backlog-burn-down.md) §4 |
| [0031](0031-capital-gains-grandfathering-and-tax.md) | Capital gains: pre-2018 grandfathering and tax-liability estimates not modelled; `AccountState`'s `> 365` days long-term rule is wrong around leap years | medium | open (2026-12-30) | root [0036](../../../docs/plans/0036-portfolio-fees-and-fy-capital-gains.md) |
| [0032](0032-oms-price-trigger-replace-gtt-oco-and-partial-bracket-fills.md) | `OrderStateMachine` quantity-only replace, missing GTT/OCO/AMO states, and `BracketOrder` partial-fill rejection | high | open (2026-12-30) | [0008](../plans/0008-unified-oms-lifecycle-margin-settlement-and-repository-api.md) (root `0037`) |
| [0033](0033-margin-collateral-settlement-dedup-and-shared-repositories.md) | Missing SPAN/collateral/MTF accounting, broken legacy `settle_trades`, unsigned short valuation, and `&mut self` repositories | high | open (2026-12-30) | [0008](../plans/0008-unified-oms-lifecycle-margin-settlement-and-repository-api.md) (root `0037`) |

## Closed Gaps

Closed and merged gaps are not listed here. Their records (closing commits, follow-ups) live in git history: `git log -p -- docs/gaps/README.md`. Numbers used so far, never reused: 0001, 0002, 0003, 0004, 0005, 0006, 0007, 0008, 0009, 0010, 0011, 0012, 0013, 0014, 0015, 0016, 0017, 0018, 0019, 0020, 0021, 0022, 0023, 0024, 0025, 0026, 0027, 0029, 0031.
