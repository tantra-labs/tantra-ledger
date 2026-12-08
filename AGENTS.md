# tantra-ledger

**L1 Heart (Rust).** OMS, FIFO tax lots, double-entry journal.

## Invariants
* `oms`: pure sync state machine (New -> Submitted -> PartiallyFilled -> Filled/Canceled/Rejected), no async.
* `portfolio`: deterministic FIFO lots, cost basis, realized/unrealized PnL (`portfolio.apply_fill(&fill)?`).
* `journal`: balanced multi-currency entries by `AccountCode`.
* Cost model: STT, stamp duty, exchange charges, SEBI fees, GST, DP charges.
* No Tokio, no wall clock; golden accounting vectors in `tests/golden/`; wasm-targetable portfolio math.

## Required skills & rules
* Skills: `simplify` and `code-review` (reviewing subagent, after non-trivial implementation).
* Rules (`.agents/rules/`, read when touching matching files): build-discipline (`--profile prod`, `make prod` before finishing), testing-and-verification (tests only in `tests/`), architecture-and-coupling, interface-first-and-modularity, coding-and-ddd.
* Always `gap-tracking` / `handoff-hygiene` when touching `docs/{gaps,plans}` or `HANDOFF.md`; `subagent-discipline` when delegating.
* Verify: `make -C tantra-ledger check`, `make -C tantra-ledger test`, `make -C tantra-ledger prod`.
