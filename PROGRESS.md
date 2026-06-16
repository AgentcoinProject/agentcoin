# Project Progress

> Last updated: ongoing

## Completed

### Disk Cleanup
- ✅ `cargo clean` freed 9.2 GB — 8.7 GB available now
- ✅ Rebuilt: `cargo check -p l2-execution -p node-runner -p p2p-network` — zero errors

### Contract Storage Persistence (MVP)
- ✅ Added `dirty_contracts: HashSet<[u8; 32]>` tracking to `L2ExecutionEngine`
- ✅ All 4 native contract handlers (SimpleStorage, BasicToken, TimeLock, L1Bridge) mark address dirty on state change
- ✅ `sync_dirty_contracts()` — blob-per-contract model: entire `HashMap<Vec<u8>, Vec<u8>>` bincode-serialized at key = contract_address in RocksDB col 1
- ✅ `load_all_contract_storage()` — reads back blob-per-contract on restart, reconstructs full storage map
- ✅ Contract state now survives restarts

### Cleanup
- ✅ Removed dead `with_persistence` constructor (unused)
- ✅ Fixed warnings in `wal.rs` (unused `Path` import)
- ✅ Fixed warnings in `miner.rs` (unused `instantiate_genesis_header` import)  
- ✅ Fixed `main.rs` — unused `PeerInfo`, moved `use std::path::Path` to top-level, fixed `pub(crate)` visibility on `Cli`/`determine_bootnode_status`, prefixed unused `tx` -> `_tx`
- ✅ Fixed `connector.rs` — removed unused `MAGIC_BYTES` import, prefixed unused `our_p2p_addr` -> `_our_p2p_addr`
- ✅ `cargo check -p l2-execution -p node-runner -p p2p-network` — zero errors, zero code warnings

### Tests
- ✅ All 6 l2-execution tests pass

## In Progress

- PQC address type + soft-fork activation (~90% complete — need actual ML-DSA-65 sig verification in L1 pipeline + tests)

## Known Items

### Pre-existing
- Cargo patch warning: `vrf v0.2.5` patch not used in crate graph (Cargo.toml)

### Potential Future Work
- Per-key dirty tracking for contract storage (currently entire contract blob is rewritten on every block)
- Better error handling in serialization path (currently logs + skips silently on bincode failure)
