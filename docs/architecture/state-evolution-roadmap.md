# State Evolution Roadmap: Practical Assessment

## Overview

This document evaluates the four architectural proposals against the existing codebase reality. Each system is rated for **feasibility** (can we build it?), **impact** (what does it buy us?), and **risk** (what could go wrong?).

---

## System 1: Verkle Trie State Compression

**Proposal:** Replace the Merkle Patricia Trie (MPT) with a Verkle Trie using vector commitments (Pedersen/KZG). Claim: 90% reduction in proof sizes, enabling stateless verification.

### Codebase Reality

The codebase has a deeply embedded MPT infrastructure:

| Layer | What exists | Lines of code |
|-------|------------|---------------|
| Storage DB | `crates/dbs/storage/src/impls/merkle_patricia_trie/` | ~15 files |
| Snapshot MPT | `snapshot_mpt.rs`, `snapshot_db.rs`, `snapshot_kv_db_sqlite.rs` | ~10 files |
| Delta MPT | `delta_db_manager.rs`, delta MPT cache logic | ~8 files |
| State overlay | `StateDb`, `StateDbExt`, overlay accounts | ~20 files |
| RPC state queries | `get_state_db_by_epoch_number`, storage key lookups | ~10 files |

**Estimated replacement cost: 40–60 files, 6–9 months for a team of 2–3 Rust engineers.**

### External Library Maturity (as of early 2026)

| Library | Status | Verdict |
|---------|--------|---------|
| `crate-crypto/rust-verkle` | **Proof-of-concept, not production** | ❌ Not safe for mainnet |
| `gballet/go-verkle` | **Deprecated** — repo states "no longer used" | ❌ Abandoned |
| Ethereum Foundation roadmap | Verkle deprioritized; exploring binary Merkle trees instead | ❌ No finalized spec |
| Arkworks / gnark (KZG libs) | Battle-tested for ZK circuits, not state trees | ⚠️ Could be adapted |

### Applying Your Verification Checklist

Your 4-point checklist is the right framework for selecting a production Verkle library. Let me map the current state of the ecosystem against it:

| Checklist requirement | State of the ecosystem | What would need to exist |
|----------------------|----------------------|--------------------------|
| **1. Multi-client diversity** — Independent Rust and Go implementations | `go-verkle` is **deprecated** (repo says "no longer used"). `rust-verkle` is a solo-maintained proof-of-concept by one EF researcher. | Two or more independently maintained implementations in different languages, with differential fuzzing between them. |
| **2. Upstream mathematical foundations** — Standardized curves, crypto logic separated from tree logic | Arkworks and gnark provide BLS12-381 for ZK circuits, but no production library wraps them for state tree operations. | A Rust crate that wraps Arkworks/gnark with a stable API for tree operations (insert, get, prove, verify). |
| **3. Rigorous validation** — Formal verification, differential fuzzing, preimage tests | No formal verification or differential fuzzing exists for any Verkle Trie implementation. The EF's Kaustinen testnet is for benchmarking, not security validation. | Formal verification of the commitment scheme (e.g., KZG in EasyCrypt) and a fuzzing harness that compares two independent implementations. |
| **4. Cryptographic agility** — Swappable commitment engine | No Verkle implementation exposes a pluggable commitment layer. | An API where `commit()` and `prove()` are traits, with KZG and IPA implementations behind the same interface. |

**Meeting your bar is the right goal, but the ecosystem isn't there yet.** The checklist describes what a production Verkle implementation would look like after years of development by a multi-team effort (similar to how Geth and Reth provide multi-client diversity for Ethereum's MPT).

This doesn't mean we abandon Verkle — it means we **track the ecosystem** and adopt it when it matures. The existing MPT+Delta MPT architecture is battle-tested (running in production on Conflux Mainnet since 2020) and meets the security bar today.

### Assessment

| Criterion | Rating |
|-----------|--------|
| Feasibility | **🔴 Very Low** — No production Rust library exists. Would need to either write from scratch (multi-year effort) or wait for the EF to finalize and implement the Verkle spec in Rust Ethereum clients (reth, etc.). |
| Impact | **🟡 Medium** — Would reduce proof sizes from ~15 KB to ~1 KB for light clients. Marginal benefit for full-node AI agents. |
| Risk | **🔴 High** — A Verkle implementation bug could cause state corruption across the entire network. MPT has ~10 years of battle-testing across dozens of independent implementations. |

### Recommendation

**Track the ecosystem, don't build it ourselves.** The right time to adopt Verkle is when:

1. The Ethereum Foundation finalizes a stable Verkle specification (currently exploring binary Merkle trees as an alternative)
2. At least one Rust Ethereum client (reth, nethermind) ships a production Verkle implementation
3. Formal verification and differential fuzzing infrastructure exists for the chosen implementation

Until then, invest in what's already working:

1. **Snapshot-based state sync** (already exists) — new nodes fetch a state snapshot, not the full MPT history
2. **Incremental MPT optimizations** — the existing Delta MPT architecture is performant for the target use case (2 blocks/s, AI agent workloads)

---

## System 2: EIP-4444 Log-Rolling with Data Availability Sampling

**Proposal:** Distribute historical data across the P2P network using a torrent-like framework. Nodes store 1 year of data, then shard and scatter it via DAS.

### Clarifying What EIP-4444 Actually Does

EIP-4444 is about **expiring** old execution data to bound node storage, not extending it. The current AgentCoin era pruning is actually *more aggressive* than EIP-4444 (5.6 hours vs 1 year). The value of EIP-4444 is:

1. **Configurable retention** — the era epoch count becomes a user-adjustable parameter rather than a hardcoded constant
2. **P2P history serving** — pruned data is served by peers on-demand, rather than being permanently lost

This is the difference between "my node can't answer queries about data older than 5.6 hours" and "my node can ask peers for old data, no single node stores everything."

### Codebase Reality

The codebase **already has era-based pruning** with the right infrastructure but limited scope:

| What exists | Current value | Would change |
|------------|--------------|-------------|
| Era epoch count (`ERA_EPOCH_COUNT`) | 20,000 epochs (~5.6h) | Configurable via `run/hydra.toml` |
| Pruning scope | Block bodies, headers, receipts, traces, tx indices | Same scope (state is NOT pruned) |
| History availability | Local only — pruned data is gone | P2P-distributed via merkle root exchange |

**The config dependency:** `ERA_EPOCH_COUNT` is currently hardcoded in `crates/parameters/src/lib.rs`. Making it configurable requires:
- `crates/parameters/src/lib.rs` — convert `ERA_EPOCH_COUNT` to a runtime config value
- `crates/config/src/configuration.rs` — add `era_epoch_count` CLI/config option
- `run/hydra.toml` — document the option

### What EIP-4444 Would Add (Net New)

| Aspect | Current (era pruning) | With EIP-4444 |
|--------|----------------------|---------------|
| Retention window | Hardcoded at ~5.6h | Configurable (default: 1 year) |
| History availability | Local only | P2P-distributed via gossip protocol |
| Historical queries | Fail for pruned data | Served by peers on-demand |
| Node storage | ~80 GB steady-state | Configurable: 50 GB–500 GB |
| Archive nodes required? | Yes, for any history beyond 5.6h | No — history is distributed |

### Relationship to `cfx_getSpeculativeState`

**These are complementary.** `cfx_getSpeculativeState` handles *future* state (what will the state look like after pending txs?). EIP-4444 handles *past* history (who can serve old block data?). Together they cover both temporal directions:

```
Past (EIP-4444): "What was the balance 1 year ago?" → peers serve it
Present (normal RPC): "What is the current balance?" → local RocksDB
Future (speculative): "What will the balance be after this tx?" → virtual execution
```

### External Maturity

| Technology | Status |
|------------|--------|
| EIP-4444 | **Deployed on Ethereum** — execution clients prune old data |
| PeerDAS | **Deployed on Ethereum mainnet (late 2025)** — P2P data availability sampling |

### Assessment

| Criterion | Rating |
|-----------|--------|
| Feasibility | **🟢 High** — The era-based pruning infrastructure already exists. The main work is making the window configurable and adding P2P serving. |
| Impact | **🟢 High** — Removes the need for dedicated archive nodes. Every node contributes to history preservation. |
| Risk | **🟡 Medium** — P2P history serving adds bandwidth overhead. Needs careful DOS protection (rate-limited serving, proof-of-work for requests). |

### Recommendation

**This is the highest-impact, lowest-risk upgrade.** The era-based pruning already works — EIP-4444 extends it with a configurable window and P2P history distribution, eliminating the archive node centralization risk.

**Implementation scope:** ~5 files
- `crates/parameters/src/lib.rs` — make `ERA_EPOCH_COUNT` configurable (add `EraEpochCount` runtime parameter)
- `crates/config/src/configuration.rs` — wire the config option through
- `crates/cfxcore/core/src/sync/` — add P2P history request/response message handlers
- `crates/cfxcore/core/src/block_data_manager/` — extend era checkpoint logic with configurable window
- `crates/network/` — add history gossip protocol (torrent-style merkle root exchange for history chunk availability)

---

## System 3: Stateless Read Caching (Witness Blocks)

**Proposal:** Nodes generate lightweight "witness blocks" during execution. When broadcasting a transaction, the node attaches a cryptographic read-witness to prove the state access is valid.

### The ZK Concern: Already Addressed

The user's proposal mentions eliminating "the requirement for AI agents to spend heavy local CPU/GPU processing power generating zero-knowledge proofs."

**Important clarification: AgentCoin never required this.** There is no ZK proof generation in the AgentCoin protocol at any layer:

| Concern | AgentCoin reality |
|---------|------------------|
| "Agents must generate ZK proofs before submitting txs" | ❌ Never required. Standard EVM transactions — sign and send. |
| "Heavy CPU/GPU burden on agents" | ❌ No CPU/GPU burden beyond standard tx signing (ECDSA). |
| "ZK proving infrastructure" | ❌ No ZK proving at any network layer. |

The `cfx_getSpeculativeState` endpoint (already implemented) achieves the user's stated goal — **sub-second agent interaction loops without any ZK complexity** — by simply executing transactions virtually against the latest committed state. No proofs needed.

If the user's concern is about **light clients** needing to verify state without downloading it, that's what stateless witnesses address. But that's a light-client optimization, not a requirement for agent participation.

### Relationship to `cfx_getSpeculativeState`

The recently-implemented `cfx_getSpeculativeState` endpoint (see `optimistic-state-speculation.md`) already **executes transactions locally and returns results without waiting for consensus**. System 3 extends this concept by:

| Capability | `cfx_getSpeculativeState` (done) | Stateless witnesses (proposed) |
|-----------|------------------------------|-------------------------------|
| Execute tx locally | ✅ Returns execution outcome | ✅ Same |
| Return speculative state | ✅ Balances, nonces, storage | ✅ Same |
| Generate verifiable proof | ❌ Returns `is_speculative: true` flag | 🔜 Attaches MPT proof that a light client can verify |
| Light client support | ❌ Requires full node trust | 🔜 Enables trustless light agents |

**The two features share the same execution pipeline** (`call_virtual`). The only difference is that stateless witnesses generate a serialized proof of the accessed state, rather than just returning the raw values.

### Codebase Reality

The codebase already has:
- **`call_virtual()`** — executes transactions against an arbitrary state snapshot
- **Execution traces** — geth-style and parity-style tracing infrastructure
- **State proof generation** — MPT proof infrastructure for light clients (`crates/dbs/storage/src/impls/proof_merger.rs`)
- **`cfx_getSpeculativeState`** — the just-implemented endpoint that does everything except generate proofs

### What's Missing

| Component | Status |
|-----------|--------|
| Witness block format | ❌ Not defined |
| Witness attachment to mempool txns | ❌ Not implemented |
| Verifier side (light client / mobile agent) | ❌ Not built |

### Assessment

| Criterion | Rating |
|-----------|--------|
| Feasibility | **🟡 Medium** — The building blocks exist (MPT proofs, execution traces, speculative state endpoint). The main work is wrapping the proof format and wiring it into P2P layers. |
| Impact | **🟡 Medium** — Primarily benefits light clients and mobile agents. Full-node agents already have the state locally. |
| Risk | **🟢 Low** — Incremental addition to existing infrastructure. Can build directly on top of `cfx_getSpeculativeState`. |

### Recommendation

**Do this after EIP-4444.** Much of the infrastructure is already built (`cfx_getSpeculativeState` handler + MPT proof merger). The remaining work is encoding proofs into a witness format and adding a verifier for light clients.

---

## System 4: Virtual State-Rent via Token Burn

**Proposal:** Instead of deleting dormant contracts, compress their storage to a "cold ledger" in RocksDB. Uncompress automatically when accessed. Never break agent logic.

### ⚠️ Key Disagreement: The Collateral Model

I understand the goal: remove friction for AI developers. Every extra concept an agent developer has to learn (storage limits, collateral, refunds) is a barrier to adoption. The vision of "write standard Solidity, the chain handles the rest" is compelling.

**However, I recommend keeping the collateral model** — here's why:

**The collateral model is the only mechanism that makes state growth self-limiting.**

```
Without collateral: state grows until disk fills up → node operator pays the bill
                   → node operators quit → network centralizes
                                      → exactly the problem Ethereum faces today

                                      With collateral:   state grows only as much as agents are willing to lock AGENTIC
                                                         → economic equilibrium emerges naturally
                                                                            → no governance, no guessing the "right" burn rate
                                                                            ```

                                                                            **Virtual state-rent via burn replaces a market equilibrium with a central planning problem.** Someone has to decide the burn rate. If it's too high, agents are priced out. If it's too low, state explodes. If it's adjustable by governance, you've created a DAO dependency that can be captured.

                                                                            The collateral model avoids ALL of these problems because it doesn't try to price storage — it just requires a refundable deposit. The market decides how much state is worth keeping.

                                                                            **What we can do instead to make agents' lives easier:**

                                                                            | Approach | What it does | Status |
                                                                            |----------|-------------|--------|
                                                                            | **Sponsorship contracts** | Agent factories pre-fund storage for sub-agents | ✅ Documented in `AI_AGENT_SPONSORSHIP.md`, Solidity contract provided |
                                                                            | **`cfx_getSpeculativeState`** | Returns speculative balance INCLUDING collateral estimates | ✅ Implemented (see `optimistic-state-speculation.md`) |
                                                                            | **Agent SDK** | Wraps `storageLimit` + collateral into simple `store(key, value)` / `free(key)` API | 📝 To build |
                                                                            | **Auto-collateral-reclaim** | Node-side tracking of reclaimable collateral, surfaced via RPC | 📝 To build |

                                                                            ### Codebase Reality

                                                                            The codebase has a **collateralized storage** system (already fully implemented):

                                                                            | Feature | Current behavior |
                                                                            |---------|-----------------|
                                                                            | Storage keys | Lock 0.0625 AGENTIC each, refunded on delete |
                                                                            | Contract code | Lock 0.5 AGENTIC/KiB, refunded on delete |
                                                                            | SELFDESTRUCT | Blocked by CIP-151; only clears on same-tx creation |

                                                                            ### What Would Change (If We Removed Collateral)

                                                                            | Aspect | Current (collateral) | Proposed (virtual rent) |
                                                                            |--------|---------------------|------------------------|
                                                                            | Storage cost | Upfront deposit, refundable | Continuous burn, no refund |
                                                                            | Contract death | Only if storage explicitly cleared | Never — moved to cold ledger |
                                                                            | Agent experience | Must manage collateral | No management needed |
                                                                            | State growth | Self-limiting (collateral = scarce resource) | Unbounded (no economic limit) |

                                                                            ### Assessment

                                                                            | Criterion | Rating |
                                                                            |-----------|--------|
                                                                            | Feasibility | **🟢 High** — Adding a "cold ledger" RocksDB tier is straightforward storage engineering. |
                                                                            | Impact | **🔴 Negative** — Removing the collateral model removes the very mechanism that makes AgentCoin's storage sustainable. |
                                                                            | Risk | **🟡 Medium** — Wrong burn rate = unusable chain or runaway disk usage. |

                                                                            ### What We CAN Build: Cold Ledger Optimization (No Protocol Change)

                                                                            The cold ledger idea CAN be implemented as a **node-level storage optimization** without touching the economic model:

                                                                            1. **RocksDB compression tier** — storage entries untouched for N years are transparently compressed using Zstd/lz4
                                                                            2. **Auto-decompress on first access** — when an agent touches a cold storage slot, the node decompresses it back into the active pool seamlessly
                                                                            3. **Crash safety** — the compression happens as a RocksDB compaction filter; if the node crashes mid-compaction, RocksDB's WAL ensures atomicity. No protocol awareness needed.

                                                                            This gives agents the "never breaks" experience the user wants, WITHOUT removing the economic self-limiting property of collateral. The state trie is still bounded by locked AGENTIC — it's just that cold entries take less physical disk space.

                                                                            **Trade-off:** Compression saves disk but not memory. Cold entries decompress on access, which adds ~1-5 ms latency on first touch. This is fine for AI agents (they're making HTTP RPC calls anyway) but matters for latency-sensitive applications.

                                                                            ---

                                                                            ## Implementation Roadmap

                                                                            ### Phase 1 (Now — 2 months): EIP-4444 + P2P History

                                                                            | Step | Effort |
                                                                            |------|--------|
                                                                            | 1. Extend era checkpoint from 5.6h to configurable window (default: 1 year) | 1 file, ~50 lines |
                                                                            | 2. Add P2P history request/response messages | 2 files, ~200 lines |
                                                                            | 3. Implement torrent-style merkle root exchange for history chunks | 2 files, ~300 lines |
                                                                            | 4. Add `cfx_getHistory` RPC that fetches from peers if local data is pruned | 1 file, ~100 lines |

                                                                            **Total: ~650 lines of Rust, no consensus changes.**

                                                                            ### Phase 2 (2–4 months): Stateless Witnesses

                                                                            | Step | Effort |
                                                                            |------|--------|
                                                                            | 1. Define witness format (serialized MPT proofs for accessed state) | 1 file, ~150 lines |
                                                                            | 2. Generate witnesses during `call_virtual` execution | 2 files, ~200 lines |
                                                                            | 3. Attach witness to mempool transactions | 2 files, ~150 lines |
                                                                            | 4. Light client verifier | 2 files, ~250 lines |

                                                                            **Total: ~750 lines of Rust, no consensus changes.**

                                                                            ### Phase 3 (4–6 months): Cold Ledger Optimization

                                                                            | Step | Effort |
                                                                            |------|--------|
                                                                            | 1. RocksDB compression tier for untouched storage | 2 files, ~200 lines |
                                                                            | 2. Auto-compress after N years of inactivity (configurable) | 1 file, ~100 lines |
                                                                            | 3. Decompress on first access (transparent to EVM execution) | 2 files, ~150 lines |

                                                                            **Total: ~450 lines of Rust, no consensus changes, no protocol impact.**

                                                                            ### Not Recommended: Verkle Trie

                                                                            | Reason | Detail |
                                                                            |--------|--------|
                                                                            | No production Rust library | Would need to write from scratch using Arkworks/gnark |
                                                                            | Spec not finalized | Ethereum abandoned the original Verkle spec; exploring alternatives |
                                                                            | Low marginal benefit | AgentCoin agents run full nodes — they already have the state locally |
                                                                            | High catastrophic risk | MPT implementation bug = chain halt. Verkle introduces new cryptographic surface area. |

                                                                            ---

                                                                            ## Summary

                                                                            | System | Do it? | Why |
                                                                            |--------|--------|-----|
                                                                            | **1. Verkle Trie** | ❌ No | Technology not mature. MPT is fine for full-node AI agents. |
                                                                            | **2. EIP-4444 + DAS** | ✅ Yes | Highest impact. Extends existing era pruning. Removes archive node centralization. |
                                                                            | **3. Stateless witnesses** | ✅ In Phase 2 | Useful for light clients. Additive to existing infrastructure. |
                                                                            | **4. Virtual rent / cold ledger** | ⚠️ Partial | Keep the collateral model (it's what bounds state growth). Add cold RocksDB compression as a node optimization. Don't remove the economic self-limiting mechanism. |
                                                                            