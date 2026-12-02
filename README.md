# व्यापार・账簿 tantra-ledger

> *Domain Heart (Zero-I/O): Order Management System (OMS), FIFO tax-lot portfolio tracking, double-entry general ledger, allocation, and performance.*

Zero-I/O pure state machine domain engine enforcing double-entry bookkeeping, multi-currency position tracking, atomic OMS state transitions, portfolio optimization, and trade performance analytics.

## Structure (Single Crate)

- `tantra-ledger` — Pure L1 domain crate exposing `oms`, `portfolio`, `journal` (`ledger`), `allocation`, `performance`, `repository`, and `sizing` modules

## Build & Test

```bash
make prod
make check
make test
```

License: AGPL-3.0.
