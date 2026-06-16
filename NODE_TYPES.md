# Node Types & Storage Requirements

**What storage optimization tiers (0–5) does each role actually need?**

> See `docs/mainnet-readiness-and-benchmarks.md` for full tier definitions.
>
> **Tier 0** = Raw ML-DSA-65 all txs (126 TB/yr archival)
> **Tier 1** = 95% Ed25519 + 5% PQC (6.2 TB/yr)
> **Tier 2** = + PK Registry (4.8 TB/yr)
> **Tier 3** = + zstd compression (1.6 TB/yr)
> **Tier 4** = + Drop PQC sigs, ZK covers validity (900 GB/yr)
> **Tier 5** = State-diff archival, no raw txs (260 GB/yr)

---

## a) Block Explorer — Low Budget ☝️

**Storage mode:** Archival — must retain full transaction history for queries.

**Minimum viable tier: Tier 3 (1.6 TB/year)** with a single 2 TB NVMe drive.
**Better: Tier 5 (260 GB/year)** — fits on any laptop SSD.

| Tier | Yearly Storage | Hardware Cost | Status |
|------|---------------|---------------|--------|
| **0** (raw PQC) | 126 TB | ❌ $10k+ enterprise SAN | Infeasible |
| **1** (95% Ed25519) | 6.2 TB | ⚠️ 2× 4 TB NVMe ($600) | Doable but tight |
| **2** (+ PK registry) | 4.8 TB | ⚠️ 2× 2 TB NVMe ($400) | Better |
| **3** (+ zstd) | **1.6 TB** | ✅ Single 2 TB NVMe ($150) | **Minimum viable** |
| **4** (+ drop PQC sigs) | 900 GB | ✅ Single 1 TB SSD ($80) | Good |
| **5** (state-diff) | **260 GB** | ✅ Any 512 GB SSD ($40) | **Best for low budget** |

**Recommended for low-budget block explorer:**
- Run **Tier 5** (state-diff archival, ~260 GB/year) — fits any consumer SSD
- For transaction-level queries the explorer needs, run a separate **full node** (~120 GB)
- Total storage: **~380 GB/year** — under $100 in SSDs
- Or skip state-diff and run **Tier 4** (~900 GB/year) if raw tx queries are critical

**What needs to be implemented for Tier 5:**
- [ ] State-diff archival storage format
- [ ] Indexer for per-transaction queries (separate from archival)
- [ ] zstd block compression

---

## b) Miners (Block Production Only)

**Storage mode:** Full node — only current state + ~1 week of recent blocks.

**Tiers needed: None (any tier works identically).**

Miners don't store historical data. They need:
- Current account state (~1–10 GB for 10M accounts)
- Recent blocks (~60 GB for 1 week)
- FishHash DAG (4 GB)
- ZK proofs for verification (~1.2 GB recent)

| Component | Size | Notes |
|-----------|------|-------|
| Current state | 1–10 GB | In-memory or RocksDB |
| Recent blocks (1 week) | ~60 GB | Ed25519 txs with compression |
| FishHash DAG | 4 GB | Read-only, shared via Arc |
| ZK proofs (1 week) | ~1.2 GB | |
| **Total** | **~70–120 GB** | Constant, does NOT grow |

**Optimization tiers are irrelevant for miners.** The full node prunes old data regardless of tier. A miner at Tier 0 uses the same ~70–120 GB as a miner at Tier 5.

**Recommendation:** Run with `storage.mode = full` and `storage.retention = 7d`. That's it.

---

## c) Just Transacting (End User Wallet)

**Storage mode:** Light client — no blockchain data stored locally.

**Tiers needed: None. Zero storage on device.**

The user runs only a wallet app that connects to a remote RPC node. The wallet stores:
- Private keys (~32–4032 bytes)
- Transaction history (~few KB from local cache)

| Component | Size |
|-----------|------|
| Private key | 32–4032 bytes |
| Address book | ~1 KB |
| **Total** | **< 1 MB** |

**The remote RPC node they connect to** needs archival storage (Tier 3 or higher). But the end user doesn't care — they just call `getBalance()` and `submitTx()`.

**Recommendation:**
- End users run a wallet app (CLI, mobile, or browser extension)
- Wallet connects to a public RPC endpoint
- No blockchain data stored locally

---

## d) Transacting & Mining (Full Node Operator)

**Storage mode:** Full node — identical to miners.

**Tiers needed: None (any tier works identically).**

Same as miners: ~70–120 GB constant, does not grow. The node prunes old blocks automatically.

| Component | Size |
|-----------|------|
| Current state | 1–10 GB |
| Recent blocks (~1 week) | ~60 GB |
| FishHash DAG | 4 GB |
| ZK proofs (~1 week) | ~1.2 GB |
| **Total** | **~70–120 GB** |

**Recommendation:** Run with `storage.mode = full`. No archival storage needed.

---

## Summary Table

| Role | Storage Mode | Tier Needed | Yearly Storage | Hardware Cost |
|------|-------------|-------------|----------------|---------------|
| **Block explorer** | Archival | **Tier 3+** (Tier 5 ideal) | 260 GB–1.6 TB | $40–$150 SSD |
| **Miner** | Full node | Any (all same) | ~70–120 GB (constant) | Any SSD |
| **End user (transact)** | Light client | None | ~0 GB | Nothing |
| **Full node operator** | Full node | Any (all same) | ~70–120 GB (constant) | Any SSD |

**Bottom line:**
- If you run a **full node** (miner or transact+mining): **storage is constant ~70–120 GB** regardless of optimization tier. Pruning handles everything.
- If you run a **block explorer** on a low budget: aim for **Tier 5 (~260 GB/year)** using state-diff archival. Skip Tier 0–2 — they're too expensive.
- If you're an **end user**: don't run a node at all. Use a wallet + RPC.
