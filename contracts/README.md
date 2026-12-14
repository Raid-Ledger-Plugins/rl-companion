# Pinned contracts

Raid Ledger owns these formats (github.com/sjdodge123/Raid-Ledger); do not
edit the files here. Re-pin by copying the folder from a newer Raid Ledger
commit and updating its source line below.

| Folder | Source | Commit |
|---|---|---|
| `bg3-save/v1/` | `packages/contract/companion/bg3-save/v1/` on `main` | `1199dc27e` (2026-11-03; adds ROK-1960 `file-name` key source + fixture, ROK-2070 §3.3 GameID hash-input wording) |
| `bg3-screenshot/v1/` | `packages/contract/companion/bg3-screenshot/v1/` on `main` | `0864fef24` (2026-11-03; ROK-1966 merged as Raid-Ledger #1934) |
| `wow-ledgerlink/v1/` | `packages/contract/companion/wow-ledgerlink/v1/` on the ROK-1964 branch (not yet on `main`) | `5dd3acd52` (2026-10-28) — re-pin from `main` once ROK-1964 merges |
| `ledgerlink-inbox/v1/` | `packages/contract/companion/ledgerlink-inbox/v1/` on the ROK-2460 branch `rok-2460-ledgerlink-inbox` (not yet on `main`) | `e4c154428` (2026-12-14) — re-pin from `main` once ROK-2460 merges, before this repo's ROK-2460 PR merges |
| `dev-bridge/v1/` | `packages/contract/companion/dev-bridge/v1/` on `main` | `1d5397a42` (Raid-Ledger #2175 squash, ROK-2190 — LedgerLink is the probe consumer: queue at `LedgerLink/DevQueue.lua`, results in `LedgerLinkDB.dev.probes`; `DungeonBuddy` readable; byte-identical to the earlier branch pin `6a3a713aa`) — re-pins copy from `main` |
