# Blockers & Work Items

Source: `todo.md` (AgentCoin Production Roadmap)

## Legend
- 🔴 **Critical** — blocks other work
- 🟡 **Medium** — important but not blocking
- 🟢 **Low** — nice to have / cleanup

---

## Phase 1: The Core Moat

### 🔴 GPU Mining Support (OpenCL/CUDA)
- [ ] Evaluate existing PoW crate for GPU compatibility
- [ ] Create OpenCL kernel for FishHash
- [ ] Create CUDA kernel for FishHash
- [ ] Auto-detect GPU hardware at startup
- [ ] Fallback to CPU mining when no GPU available
- [ ] Benchmarks: compare GPU vs CPU hashrate

---

## Phase 2: The Compute Engine

### 🟡 L2 Rollup Client with External DA
- [ ] Research Celestia/EigenDA integration paths
- [ ] Design DA client module
- [ ] Implement blob submission for L2 batches
- [ ] Implement blob retrieval for L2 verification
- [ ] Tests

### 🟢 AI Agent SDK Integration
- [ ] Define SDK API surface
- [ ] Package as standalone crate/npm package
- [ ] Documentation + examples

---

## Phase 3: The Quantum Shield

### 🟡 PQC Address Type + Soft-Fork Activation
- [x] Define `CIP_PQC_TYPE` (0x05) as the PQC transaction type byte
- [x] Add `is_pqc()` to `Transaction` enum (placeholder — returns false for now)
- [x] Add `pqc_activation: BlockHeight` to `TransitionsEpochHeight` config
- [x] Add `pqc_activation: bool` to `Spec` and `ConsensusGasSpec`
- [x] Add `check_pqc_transaction()` to verification pipeline
- [x] Wire into `verify_transaction_common()` and `fast_recheck()`
- [x] Define `CipPqcTransaction` struct with ML-DSA-65 fields (pqc_public_key, pqc_signature)
- [x] Add `CipPqc` variant to `TypedNativeTransaction` enum
- [x] All `Transaction` methods updated (type_id, after_1559, is_pqc, hash_for_compute_signature, etc.)
- [x] RLP encoding/decoding for CIP_PQC_TYPE (0x05)
- [x] `derive_pqc_sender()` via keccak256("agentcoin-pqc" || pk)
- [x] `SignedTransaction::new()` handles PQC sender derivation
- [x] `check_low_s`, `check_y_parity`, `recover_public` skip for PQC
- [x] `verify_public` returns true for PQC (full ML-DSA-65 verification TBD in pipeline)
- [ ] Wire actual ML-DSA-65 signature verification into L1 verification pipeline
- [ ] Tests

## Completed ✅
- Contract storage persistence (blob-per-contract model)
- Contract storage restoration on startup
- Removed dead `with_persistence` constructor
- Fixed all compiler warnings in `l2-execution`, `node-runner`, `p2p-network`
- All 6 l2-execution tests pass
- Disk cleanup: freed 9.2 GB

---

## In Progress
- (next item to start)
