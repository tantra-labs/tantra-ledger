# Plans Index — `tantra-ledger`

Per workspace rule `.agents/rules/gap-tracking.md`:
- **Gaps** (`docs/gaps/XXXX-*.md`): individual missing features, stubs, or rule violations.
- **Plans** (`docs/plans/XXXX-*.md`): collections of gaps.
- When implemented, plan documents are cleaned up from `docs/plans/` and recorded in this index.
- Numbering is per-repo, sequential, never reused.

The former `docs/roadmap/` directory has been dismantled into this index plus
`docs/gaps/` and `docs/design/`: the completed Tier 1B migration milestones and
the subsequent allocation/performance landings live in
[`docs/design/architecture.md`](../design/architecture.md) and
[`docs/design/implementation-record.md`](../design/implementation-record.md);
every remaining roadmap item is now a numbered gap under
[`docs/gaps/`](../gaps/README.md), grouped into the active plans below.

## Active Plans

| # | Title | Target Scope | Status |
|---|-------|--------------|------|
| [0008](0008-unified-oms-lifecycle-margin-settlement-and-repository-api.md) | Unified OMS Lifecycle (Modify/GTT/OCO/Bracket), Margin & Settlement Accounting, and Shared Repository API | `tantra-ledger` (`oms`, `portfolio`, `journal`, `sizing`, `repository`) | Proposed (2026-12-30; root plan `0037`) |

## Implemented Plans

Implemented, retired and superseded plans are not listed here. Their records (closing commits, follow-ups) live in git history: `git log -p -- docs/plans/README.md`. Numbers used so far, never reused: 0001, 0002, 0003, 0004, 0005, 0006, 0007.
