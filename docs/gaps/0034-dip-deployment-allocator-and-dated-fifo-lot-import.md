# 0034 — Calendar-only equal-weight allocator lacks drawdown/dip `CapitalDeploymentPolicy`, dry-powder reserve, and dated FIFO tax-lot import

**Status**: open (2027-01-01)  
**Plan**: root [`0038`](../../../docs/plans/0038-research-workbench-dynamic-ui-and-broker-bridge.md)

## What's stubbed or hardcoded

1. **No market-down / drawdown capital deployment engine**: `tantra_ledger::allocation` (`rebalance_equal_weight_lot_pool`) assumes whatever cash/SIP is passed in should be deployed 100% immediately at equal weights. There is no pure domain evaluator for `CapitalDeploymentPolicy` (`DipTriggerSpec` drawdown tiers, RSI/SMA/VIX regime triggers, dry-powder reserve accounting, cooldown sessions, incremental drop steps, or monthly budget caps) or non-equal cross-sectional `WeightingModel`s (index weights, factor target weights).
2. **No external dated FIFO tax-lot import & reconciliation**: `Portfolio` / `AccountState` matches lots only from live/paper `apply_fill` events; there is no domain method to import or reconcile external broker holdings + historical dated tradebook `ImportedTaxLot`s (preserving acquisition dates for accurate Indian FY STCG/LTCG holding-period classification and tax-aware rebalance previews).

## Why

Initial allocation math targeted a single equal-weight calendar Lot-SIP reference backtest (`10_alpha30_lot_sip_backtest.py`) and greenfield paper accounts.

## How to close it

1. Implement pure zero-I/O, zero-clock, `Decimal`-only `evaluate_capital_deployment(...)` and generalized `rebalance_weighted_lot_pool(...)` in `tantra-ledger::allocation`, decoupling *how much cash/reserve to deploy on a given session (calendar base + dip/drawdown tranches)* from *target cross-sectional weights*.
2. Add `import_holdings_and_fifo_lots(...)` on `tantra-ledger` portfolio/lot aggregates with dry-run diff calculation (`PortfolioImportPreview`), invariant validation (non-negative `Decimal` qty/cost, FIFO residual matching open holding quantity), and property + golden tests in `tests/`.
