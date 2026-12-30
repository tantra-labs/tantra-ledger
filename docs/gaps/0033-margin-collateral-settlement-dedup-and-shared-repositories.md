# Gap 0033 — Missing SPAN/collateral/MTF accounting, broken legacy `settle_trades`, unsigned short valuation, and `&mut self` repositories

- **Status**: open (2026-12-30)
- **Plan**: [`0008`](../plans/0008-unified-oms-lifecycle-margin-settlement-and-repository-api.md) (root [`0037`](../../../docs/plans/0037-systematic-categorized-api-architecture.md))
- **Target Scope**: `tantra-ledger/crates/tantra-ledger/src/{portfolio,sizing,repository,journal/mod}.rs`

## What's stubbed or hardcoded

1. **Zero Margin, Collateral, or MTF Accounting**: `tantra-ledger` has no SPAN/exposure margin block ledger, no pledged Demat collateral haircut / SEBI 50:50 cash-collateral tracker, and no MTF funded-delivery interest ledger.
2. **Competing Settlement Paths & Unblocked Demat Sells**: `SettlementEngine::settle_instruction` (`src/portfolio.rs:373-383`) debits `remove_free` on T+1 without blocking sold shares in `DematHoldings::unsettled_payables` (`line 169`, never read or written) at trade execution; meanwhile legacy `settle_trades` (`src/portfolio.rs:1954-2065`) uses `u64`/`i64` paise and loops across **all** accounts in `PortfolioState` for every trade (`line 1966`).
3. **Short Position Equity Inversion in `evaluate_risk_budget`**: `src/sizing.rs:94-101` values positions at `entry_price` instead of mark price and **adds** short position value to `total_equity` instead of subtracting short liability.
4. **`&mut self` Single-Tenant Repository Traits**: `OrderRepository`, `AccountRepository`, `PositionRepository`, and `LedgerRepository` (`src/repository.rs:133-209`) take `&mut self` (blocking `Arc<dyn *Repository>` sharing) and `LedgerRepository::get_balance(&self, &AccountCode)` (`line 208`) lacks an `AccountId` parameter.

## Why

Legacy `honba` settlement/repository code remained alongside newer `SettlementEngine` and `DoubleEntryLedger` types without a consolidation pass.

## How to close it

1. Add `MarginBlock`, pledged-collateral haircut, and MTF accrual posting methods to `DoubleEntryLedger` and `AccountState` (retiring duplicate `TaxCalculator` alongside gap `0030`).
2. Wire trade-time `unsettled_payables` blocking in `SettlementEngine`, delete `settle_trades` + `portfolio::Fill`, and fix `evaluate_risk_budget` to take market marks and signed short liabilities.
3. Convert repository trait methods to `&self` (`Send + Sync`) and scope `get_balance` by `&AccountId` (`make prod`).
