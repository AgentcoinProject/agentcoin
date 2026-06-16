# Optimistic State Speculation

## The Problem: PoW Latency vs. AI Agent Interaction Speed

AgentCoin targets 1-second block times with a Tree-graph DAG consensus. However, even with fast blocks, the **state finality** problem remains:

| Event | Latency | Why |
|-------|---------|-----|
| Block mined | ~1 s | Target block time |
| Block executed | +0 s | Execution is near-instant for most blocks |
| State becomes queryable | ~0 s | Available at `LatestState` epoch |
| Finality (negligible reorg risk) | ~5 s | ~5 blocks deep before confirmation risk drops below 1 in 10³ |
| Finality (near-absolute) | ~20–40 s | ~20–40 blocks for the GHAST tree-graph to settle |

For AI agents that need **sub-second interaction loops**, waiting for state finality is not acceptable. An agent cannot:
- Read the consequence of Agent A's transaction
- Wait 5 seconds for finality
- Make a decision and broadcast its own transaction
- Wait another 5 seconds
- ...and still maintain a responsive user experience

## The Solution: Optimistic State Speculation

**Fix A** introduces a specialized JSON-RPC endpoint that returns the state *as if* pending transactions in the mempool had already been committed:

### `cfx_getSpeculativeState`

```
# Request
{
  "jsonrpc": "2.0",
  "method": "cfx_getSpeculativeState",
  "params": [
    {
      "transactions": ["0x..."],       # Transaction hashes to simulate
      "addresses": ["agentic:..."],    # Addresses to query
      "storage_keys": [                # Specific storage keys
        {"address": "agentic:...", "position": "0x..."}
      ],
      "max_spec_depth": 2              # Max speculative blocks ahead
    }
  ],
  "id": 1
}

# Response
{
  "jsonrpc": "2.0",
  "result": {
    "block": "0x...",
    "speculative_epoch": 1042,
    "balances": {
      "agentic:...": "0x...",
      "agentic:...": "0x..."
    },
    "storage": {
      "agentic:...": {
        "0x...": "0x..."
      }
    },
    "nonces": {
      "agentic:...": "0x..."
    },
    "is_speculative": true,            # ⚠️ Tells agents this is NOT finalized
    "confidence": 0.997                # Estimated probability this state is correct
  }
}
```

### How it works at the node level

When Agent A broadcasts a transaction, the node:

1. **Pools the transaction** into the mempool (standard)
2. **Executes it in memory** against the latest finalized state (not written to disk)
3. **Maintains a speculative state delta** — an ephemeral overlay on top of the committed state trie
4. **Applies subsequent pending txns** from the same sender on top of this overlay
5. **Serves `cfx_getSpeculativeState`** queries from this in-memory overlay

Agent B can query this speculative state, see Agent A's balance change as if it had already been mined, and act on it immediately — without waiting for a PoW block.

---

## Trade-off Analysis

Fix A is not free. It shifts risk from the consensus layer onto the application layer. Agents must be programmed to handle these four critical failure modes:

### 1. State Cascading Rollbacks (The Domino Effect)

**The Problem:**

If Agent B takes an action based on a speculative state from Agent A, and Agent C takes an action based on Agent B's speculatively altered state, they form a dependency chain:

```
Agent A tx in mempool
  → Agent B reads speculative state (sees A's change)
    → Agent B broadcasts tx based on that state
      → Agent C reads speculative state (sees A's + B's changes)
        → Agent C broadcasts tx
```

**The Risk:** If Agent A's transaction gets dropped (stale nonce, low gas price, mempool eviction) or reorged out, the entire chain of events collapses. The node must throw out the speculative state overlay and roll back in-memory state. Agent C's transaction, which was valid against the speculative state, may now be invalid.

**The AI Impact:**

Agents must be programmed to handle state rollback gracefully:

| Phase | Agent behavior |
|-------|---------------|
| Pre-broadcast | Log the speculative block hash and epoch the state was based on |
| Post-broadcast | Poll `cfx_getTransactionReceipt` for the actual mined receipt |
| On confirmation | Compare speculated state against actual state — detect divergence |
| On rollback | Reverse off-chain business logic (e.g., mark "speculative asset" as phantom) |

**Implementation pattern for agent software:**

```typescript
interface SpeculativeAction {
  id: string;
  speculatedState: SpeculativeStateResponse;
  broadcastTx?: string;
  minedReceipt?: TransactionReceipt;
  status: 'pending' | 'confirmed' | 'rolled_back';
  rollbackHandler?: () => Promise<void>;
}

class SpeculativeAgent {
  private pending: Map<string, SpeculativeAction> = new Map();

  async act(action: Action): Promise<SpeculativeAction> {
    // 1. Read speculative state
    const state = await rpc.cfx_getSpeculativeState({ ... });

    // 2. Record what we're about to do
    const sa: SpeculativeAction = {
      id = uuid(),
      speculatedState: state,
      status = 'pending'
    };
    this.pending.set(sa.id, sa);

    // 3. Execute on-chain action
    const txHash = await rpc.sendRawTransaction(signedTx);
    sa.broadcastTx = txHash;

    // 4. Wait for actual confirmation (not speculative)
    const receipt = await pollForReceipt(txHash, 10000 /* 10s timeout */);
    sa.minedReceipt = receipt;

    // 5. Compare speculation vs reality
    const actualState = await rpc.cfx_getBalance(sa.speculatedState.addresses[0]);
    if (actualState !== sa.speculatedState.balances[0]) {
      sa.status = 'rolled_back';
      await sa.rollbackHandler?.();
    } else {
      sa.status = 'confirmed';
    }
    return sa;
  }
}
```

---

### 2. Susceptibility to Speculative Front-Running & MEV

**The Problem:**

Because speculative states are exposed via an open JSON-RPC endpoint, malicious actors can poll this endpoint to see exactly which transactions nodes are simulating *before* they are mined into the PoW DAG.

An MEV bot can:

1. Monitor the mempool for pending transactions
2. Query `cfx_getSpeculativeState` to preview the state change
3. Construct a front-running transaction with a higher gas price
4. Mine the front-run before Agent A's transaction

**The AI Impact:**

Honest AI agents will suffer heavy slippage or MEV losses unless they use protective measures:

| Protection | How it works | Trade-off |
|-----------|-------------|-----------|
| **Private mempool** | Broadcast to a trusted node only | Centralization risk; defeats P2P propagation |
| **Commit-reveal** | Submit a hash commitment first, then reveal the actual data | Two transactions needed; doubles latency |
| **Encrypted mempool** | Encrypt the transaction body; decrypt only after inclusion | Requires threshold decryption mechanism |
| **Shielded transactions** | Use the Conflux internal contract for private state | Limited to Conflux-native operations |

**Recommendation for agent frameworks:** Run your own node with speculative state access restricted to trusted agents via a local RPC binding (e.g., `jsonrpc_local_http_port`). Never expose `cfx_getSpeculativeState` on a public endpoint. The local RPC port (`127.0.0.1:12539` vs the public `0.0.0.0:12537`) provides this isolation — use it.

---

### 3. Increased Node CPU and RAM Burden

**The Problem:**

To provide an accurate `cfx_getSpeculativeState`, the node cannot just read what is written to RocksDB. It must continuously maintain an active, unfinalized state tree in system memory:

| Resource | Without speculation | With speculation |
|----------|-------------------|-----------------|
| **State reads** | RocksDB lookup (disk) | RocksDB + in-memory delta (RAM) |
| **State writes** | Only on block execution | On every mempool insertion |
| **Mempool size** | Limited by disk I/O | Limited by RAM |
| **Reorg handling** | None | Must revert in-memory delta on reorg |
| **Baseline RAM** | ~70 MB | ~100 MB (light agent activity) → ~2 GB (heavy) |

**The Scaling Concern:**

If thousands of AI agents broadcast complex, high-frequency smart contract calls simultaneously, node RAM and CPU usage will skyrocket:

```
1,000 agents × 1 tx/s × 50 KB state diff per tx = 50 MB/s speculative delta
→ 50 MB allocated and freed every second
→ CPU spikes during TPS bursts
→ Cache thrashing on RocksDB's block cache
```

**Mitigation at the node level:**

The speculative delta should be a **bounded, LRU-evicted in-memory overlay**, not an infinite buffer:

```
┌─────────────────────────────────────┐
│  Committed State (RocksDB, disk)    │  ← Finalized, pruned
├─────────────────────────────────────┤
│  Speculative Delta (in-memory, RAM) │  ← Ephemeral, bounded
│  ┌───────────────────────────────┐  │
│  │ tx_0xdead → {balance: +100}  │  │
│  │ tx_0xbeef → {storage: 0x42}  │  │
│  │ ...                          │  │  ← LRU eviction when full
│  └───────────────────────────────┘  │
├─────────────────────────────────────┤
│  Data Access Layer                  │
│  - If key in delta → return delta   │
│  - If key not in delta → RocksDB    │
└─────────────────────────────────────┘
```

**Delta size limits:**

| Parameter | Default | Rationale |
|-----------|---------|-----------|
| `spec_state_max_entries` | 100,000 | ~30 MB RAM at 300 B/entry |
| `spec_state_max_age_epochs` | 100 epochs | ~100 seconds of speculation window |
| `spec_state_max_txns_per_account` | 10 | Limits single-agent DoS via nonce spam |
| `spec_state_eviction_policy` | LRU | Evicts oldest entries first |

---

### 4. Speculative Denial of Service (DoS) Attacks

**The Problem:**

On a pure PoW chain, users pay gas to actually mine a block. However, querying a `cfx_getSpeculativeState` endpoint is usually free. This creates an attack vector:

1. Malicious agent broadcasts thousands of complex transactions with gas prices too low to ever be mined
2. Each transaction is complex (e.g., iterating over a large array in a contract)
3. The node simulates each one to update the speculative state
4. Node CPU saturates on simulation
5. Legitimate agents can't get speculative state responses

**The AI Impact:**

Node operators may need to throttle or rate-limit `cfx_getSpeculativeState` to prevent CPU exhaustion, which then impacts honest agents.

**Mitigation at the protocol level:**

See the [Three Protocol-Level Rules](#three-protocol-level-mitigations) below.

---

## Three Protocol-Level Mitigations

To make Fix A viable in production, the following three rules must be implemented at the protocol level:

### Mitigation 1: Bounded Speculation Depth

Limit the speculative RPC to look a **maximum of N blocks ahead** of the PoW pivot chain. Do not allow agents to speculate infinitely down a chain of unconfirmed dependencies.

```
cfx_getSpeculativeState.max_spec_depth = 2  # Max 2 speculative blocks
                                               # (about 2 seconds of speculation)
```

**Why 2?** The GHAST tree-graph typically resolves forks within 1–2 blocks. A depth of 2 captures the most common case (Agent A's tx gets mined in the next block) without enabling deep dependency chains.

**Constraint enforcement:**

```rust
if request.max_spec_depth > MAX_SPEC_DEPTH {
    bail!("max_spec_depth exceeds limit of {}", MAX_SPEC_DEPTH);
}
```

The node should **reject** any request exceeding the limit, rather than silently truncating it. This ensures agents know the bound they are working within.

### Mitigation 2: The Blame-Score Framework

Utilize the existing Conflux **blame** mechanism. Every block header contains a `blame` field that indicates how many prior blocks its miner considers invalid. This same infrastructure can power a reputation system for speculative agents:

**How it works:**

1. Each agent's transactions carry a `blame_score` metric tracked per public key/IP
2. If an agent broadcasts a transaction that:
   - Fails execution in the speculative layer (e.g., out-of-gas, revert)
   - Expires from the mempool without being mined
   - Causes a speculative state rollback due to nonce reorder
3. ...the node increments the agent's `blame_score`
4. Once `blame_score > threshold`, the node:
   - Throttles RPC responses for that agent at the P2P layer
   - Drops future mempool transactions from that public key
   - Applies backpressure proportional to the blame score

**Existing infrastructure (from codebase):**

```rust
// crates/cfxcore/core/src/consensus/consensus_inner/mod.rs
pub static ref INVALID_BLAME_OR_STATE_ROOT_COUNTER: Arc<dyn Counter<usize>> = ...;

// Blame verifier processes epochs to check for invalid blocks
// crates/cfxcore/core/src/consensus/consensus_inner/blame_verifier.rs
BlameVerifier {
    blame_sender: Arc<Channel<(u64, Option<u64>)>>,
    // ...
}
```

**Proposed integration:**

| Event | Blame score delta |
|-------|------------------|
| Tx simulated successfully matches mined result | -1 (recovery) |
| Tx never mined (expired from mempool) | +1 |
| Tx executed but reverted in speculative layer | +2 |
| Tx caused a nonce reorder cascade | +5 |
| Tx repeatedly submitted with extremely low gas price | +10 |
| Threshold for throttling | 50 |

### Mitigation 3: Strict Speculative Mempool Fees

Nodes should only include a transaction in the speculative state calculation if its offered CIP-1559 gas fee **meets a minimum threshold**. This prevents free speculative DoS:

```rust
fn is_eligible_for_speculation(tx: &Transaction) -> bool {
    let min_fee = self.config.spec_min_gas_price;
    let effective_fee = tx.effective_gas_price(self.base_fee);
    
    // Must meet minimum threshold AND be at least the current base fee
    effective_fee >= min_fee && effective_fee >= self.base_fee
}
```

**Design principle:** Only transactions that are *economically viable* to mine should be speculatively simulated. If a transaction wouldn't pay enough gas to enter a block, it shouldn't consume node resources for speculation either.

**Configuration options:**

| Parameter | Default | Effect |
|-----------|---------|--------|
| `spec_min_gas_price_delta` | 10% above base fee | Only simulate txns paying ≥110% of base fee |
| `spec_max_txns_per_call` | 50 | Max txns to simulate per `cfx_getSpeculativeState` call |
| `spec_enforce_fee_threshold` | true | Reject speculation for under-priced txns |
| `spec_whitelist` | (empty) | Addresses exempt from fee threshold (e.g., trusted agents) |

---

## Current Implementation (V1)

### Status: ✅ Implemented

The `cfx_getSpeculativeState` RPC endpoint has been implemented across three crates:

| Component | File | Status |
|-----------|------|--------|
| **RPC types** | `crates/rpc/rpc-cfx-types/src/speculative_state.rs` | ✅ Done |
| **API trait** | `crates/rpc/rpc-cfx-api/src/cfx/mod.rs` | ✅ Done |
| **Handler** | `crates/rpc/rpc-cfx-impl/src/cfx_handler.rs` | ✅ Done |

### V1 Capabilities

- Accepts addresses (balance + nonce), storage keys, and `TransactionRequest` objects
- Executes each tx virtually via the existing `call_virtual()` pipeline
- Returns speculative balances (base balance minus simulated fees) and nonces (base nonce + pending tx count)
- Automatically detects mempool-pending transactions for queried addresses and includes them in nonce projections
- Validates address networks and bounds `max_spec_depth` (max 5)
- Returns execution results (gas used, output, success/failure) for each simulated tx

### V1 Limitations

| Limitation | Why | Future fix |
|-----------|-----|-----------|
| Storage reads from base state only | `call_virtual()` doesn't return the mutated `State` object | V2: Modify executor to return final state overlay |
| Tx hash returned as zero | `TransactionRequest` uses fake signing (no real signature) | V2: Accept raw tx bytes or support hash lookup |
| Balance approximation for mempool txns | Can't execute mempool txns without agent cooperation | V2: Speculative state overlay cache |
| Single tx simulation per call | Multiple txs from same address are chained correctly, but cross-contract dependencies not simulated | V2: Stateful overlay that accumulates changes |

### Future Phases (V2+)

| Phase | Description |
|-----------|-------------|
| **Phase 2** (overlay): `SpeculativeStateCache` — LRU-bounded in-memory overlay that persists speculative state across RPC calls |
| **Phase 3** (security): `SpeculativeFeeFilter` — reject speculation for under-priced txns (free DoS protection) |
| **Phase 4** (reputation): `BlameScoreTracker` — per-agent blame scoring and throttling |
| **Phase 5** (optimization): Encrypted mempool support, private tx ordering

---

## Summary

| Aspect | Evaluation |
|--------|-----------|
| **✅ Core benefit** | Enables sub-second agent interaction loops on a PoW chain |
| **✅ Existing infra** | `call_virtual()`, state overlay, blame system all exist |
| **⚠️ Risk 1: Cascade rollbacks** | Agents must implement rollback handlers; manageable with disciplined patterns |
| **⚠️ Risk 2: MEV/Front-running** | Mitigated by local-only RPC binding; private mempools for advanced use |
| **⚠️ Risk 3: Node RAM/CPU** | Mitigated by bounded delta, LRU eviction, and configurable limits |
| **⚠️ Risk 4: DoS** | Mitigated by fee threshold + blame scoring + bounded speculation depth |
| **🔬 Net assessment** | Viable for light-to-moderate agent activity. Heavy use requires private node infrastructure. |
