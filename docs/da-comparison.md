# Data Availability Layer Comparison for AgentCoin L2 Rollup

> **Last updated:** June 2026
>
> AgentCoin L2 posts ~100KB batches containing serialized L2 transactions,
> state diffs, and STARK validity proofs. This document compares DA options
> for mainnet deployment, ordered by security model.

---

## 1. Ethereum Blobs (EIP-4844) — Industry Standard

| Aspect | Detail |
|--------|--------|
| **Type** | On-chain DA (L1 blob space) |
| **Max blob size** | ~128 KB — fits our 100 KB batches perfectly |
| **Cost** | Blob gas market: ~$10–$20/GB ($0.001–$0.002 per 100KB batch at average load) |
| **Finality** | ~12 min (Ethereum finality) |
| **Security** | Inherits full Ethereum consensus security |
| **Testnet** | Sepolia, Holesky (free) |
| **Production-readiness** | ✅ **Production-ready** — used by Arbitrum, Optimism, Base, zkSync |

**Pros:**
- Highest security — DA verified by all Ethereum validators
- No additional trust assumptions
- Native blob type perfectly sized for our batches
- Largest ecosystem of tooling and L1 bridging

**Cons:**
- Most expensive option during blob fee spikes
- Needs ETH for gas (volatile $ cost)
- Blob retention window is ~18 days (L1 nodes prune old blobs)

---

## 2. Celestia — Best Modular DA

| Aspect | Detail |
|--------|--------|
| **Type** | Modular DA layer |
| **Cost** | ~$0.02–$0.06/MB ($0.0002–$0.0006 per 100KB batch) |
| **Finality** | ~10–30 seconds |
| **Security** | Tendermint consensus + 2D Reed-Solomon erasure coding + DAS |
| **Testnet** | Arabica, Mocha (free tokens via Discord faucet) |
| **Production-readiness** | ✅ **Production-ready** — used by Eclipse, movement, Stackr |

**Pros:**
- ~100x cheaper than Ethereum blobs
- Fast finality
- Light nodes do Data Availability Sampling (DAS) — scalable verification
- Native blob namespaces for application isolation

**Cons:**
- Additional trust in Celestia validator set
- Need to bridge TIA tokens or use a RaaS provider
- Operate a light node or pay for RPC access
- Blob data not automatically bridged to Ethereum (needs a bridge contract)

**Gateways / RaaS:**
- [Celestia RaaS](https://celestia.org/build/raas/) providers: AltLayer, Conduit, Gateway
- Can pay in stablecoins via these providers instead of TIA

---

## 3. NEAR DA — Cheapest Option

| Aspect | Detail |
|--------|--------|
| **Type** | Sharded DA on NEAR protocol |
| **Cost** | ~$0.0033 per 100KB (near-zero) |
| **Finality** | ~2–4 seconds |
| **Security** | NEAR Nightshade sharding |
| **Testnet** | NEAR testnet (free) |
| **Production-readiness** | ✅ **Production-ready** — integrated with OP Stack, Polygon CDK |

**Pros:**
- Essentially zero cost for our batch sizes
- Already integrated with major rollup frameworks
- Simple REST API; no need to run a light node

**Cons:**
- NEAR validator set security (lower economic security than Ethereum)
- Data not automatically verified on Ethereum L1
- Relatively new for DA-specific use (launched 2024)

---

## 4. Avail DA

| Aspect | Detail |
|--------|--------|
| **Type** | Modular DA + DAS |
| **Cost** | ~$0.01–$0.05/MB (competitive with Celestia) |
| **Finality** | ~20 seconds |
| **Security** | Nominated PoS + Kate polynomial commitments + DAS |
| **Testnet** | Avail testnet (free) |
| **Production-readiness** | ✅ **Production-ready** — mainnet launched Q3 2024 |

**Pros:**
- KZG commitments enable trustless verification on L1
- Built for modular stacks (polyglot support: EVM, SVM, MoveVM)
- App-specific data namespaces

**Cons:**
- Newer ecosystem, fewer production rollups than Celestia
- Need AVAIL tokens for fees
- Less RaaS provider support

---

## 5. EigenDA — Restaked Security

| Aspect | Detail |
|--------|--------|
| **Type** | Restaked DA via EigenLayer |
| **Cost** | Free tier: 1.28 KiB/s for 12 months; then bandwidth-based pricing |
| **Finality** | ~10 minutes (dispersal + confirmation) |
| **Security** | Ethereum-restaked security (the same validators securing ETH) |
| **Testnet** | Holesky (free, rate-limited to 3.1 KiB/s) |
| **Production-readiness** | ✅ **Production-ready** — used by Celo, Movement, Fluent |

**Pros:**
- Inherits Ethereum validator security without Ethereum blob costs
- Free tier for testing (12 months)
- Blobs are confirmed on Ethereum L1 via EigenLayer contracts

**Cons:**
- Need to contact Eigen Labs for production pricing
- Dispersal latency is higher than Celestia
- Requires eigenda-proxy middleware
- Free tier throughput is very limited (1.28 KiB/s)
- Must manage quorum tracking on Ethereum L1

---

## 6. Custom DAC (Data Availability Committee)

| Aspect | Detail |
|--------|--------|
| **Type** | Permissioned committee |
| **Cost** | Infrastructure-only (~$50–$500/mo for 3–5 nodes) |
| **Finality** | Near-instant (1–2 seconds) |
| **Security** | Trusted committee of 3–7 nodes |
| **Testnet** | Trivial to run locally |
| **Production-readiness** | ✅ **Production-ready** — Arbitrum Nova, zkSync Era (auxiliary) |

**Pros:**
- Absolute cheapest at scale
- Lowest latency
- Full control over infrastructure
- No token exposure

**Cons:**
- **Not trustless** — committee must be trusted
- Requires key management and node ops
- Centralization risk
- May not satisfy "rollup" definitions for some bridges

---

## Recommendation — Tiered Strategy

```text
┌─────────────────────────────────────────────────────────┐
│                   AgentCoin DA Strategy                   │
├─────────────────────────────────────────────────────────┤
│                                                         │
│  DEVELOPMENT (now)                                       │
│  ┌──────────────────────────────────────────────┐       │
│  │  MockDaClient (filesystem, $0, offline)       │       │
│  └──────────────────────────────────────────────┘       │
│                                                         │
│  TESTNET (next)                                          │
│  ┌──────────────────────────────────────────────┐       │
│  │  Celestia Arabica (free testnet tokens)       │       │
│  │  or EigenDA Holesky (free, rate-limited)      │       │
│  └──────────────────────────────────────────────┘       │
│                                                         │
│  MAINNET (launch)                                        │
│  ┌──────────────────────────────────────────────┐       │
│  │  Ethereum Blobs (EIP-4844) — HIGH SEC        │       │
│  │  + Celestia — LOW COST fallback              │       │
│  │  (dual-DA for rollup safety)                 │       │
│  └──────────────────────────────────────────────┘       │
│                                                         │
└─────────────────────────────────────────────────────────┘
```

### Launch Recommendation

**Primary:** Ethereum Blobs (EIP-4844)
- Highest security, native L1 verification
- 128 KB blob limit perfectly fits 100 KB batches
- Pay in ETH (already needed for L1 interactions)

**Secondary:** Celestia DA
- Use as a backup/low-cost DA channel
- Post bloom-filtered batch summaries to Celestia for fast sync
- Full batches to Ethereum blobs for canonical chain

**RaaS Consideration:**
Use a provider like AltLayer or Conduit to abstract both costs into
a single stablecoin monthly bill — eliminates token price volatility risk.

---

## Cost Projection (100 KB batches, 1 batch/min)

| DA Layer | Cost/batch | Cost/day | Cost/month |
|----------|-----------|----------|------------|
| Ethereum Blobs (avg) | $0.0015 | $2.16 | $65 |
| Celestia | $0.00004 | $0.06 | $1.80 |
| NEAR DA | $0.0033 | $4.75 | $143 |
| Avail DA | ~$0.00003 | ~$0.04 | ~$1.20 |
| EigenDA (free) | $0.00 | $0.00 | $0.00 (12 mo) |
| Custom DAC | $0.000001 | $0.001 | $0.03 |

All costs approximate as of June 2026. Token prices fluctuate.
