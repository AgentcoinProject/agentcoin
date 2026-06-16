# AgentCoin

**A lightweight, high-performance blockchain node optimized for AI agents and autonomous systems.**

AgentCoin is a PoW-only fork of the Conflux-Rust protocol, stripped of Proof-of-Stake components, test files, benchmarks, and non-essential documentation. It retains the core Conflux architecture — Tree-graph DAG consensus, dual-space execution (Core + eSpace), and EVM compatibility — while achieving a ~70% smaller footprint. This makes it ideal for agentic applications, automated trading, and any environment where a lean, fast blockchain node is needed.

## Key Features

- **PoW-only**: Proof-of-Work consensus — PoS removed entirely
- **Dual-space execution**: Native (Core) and Ethereum (eSpace) spaces
- **High-throughput**: Tree-graph DAG consensus with 1s block targets
- **Lean footprint**: ~70% smaller than upstream Conflux-Rust
- **Aggressive pruning**: Full nodes discard historical block data after ~5.6 hours
- **EVM-compatible**: Run Solidity smart contracts in eSpace

---

## Table of Contents

- [Building from Source](#building-from-source)
- [Quick Start](#quick-start)
- [Running a Node](#running-a-node)
- [Mining](#mining)
- [Chain IDs & Networks](#chain-ids--networks)
- [Configuration](#configuration)
- [Architecture](#architecture)
- [Storage Pruning](#storage-pruning)
- [Differences from Upstream](#differences-from-upstream)
- [Whitepaper & Resources](#whitepaper--resources)
- [Community](#community)
- [License](#license)

---

## Building from Source

### Prerequisites

| Dependency | Version | Notes |
|-----------|---------|-------|
| Rust toolchain | See `rust-toolchain.toml` | Install via [rustup](https://rustup.rs) |
| Clang/LLVM | ≥ 14 | Required for RocksDB |
| CMake | ≥ 3.20 | Required for native dependencies |
| pkg-config | any | Build dependency resolution |

### Build Steps

```bash
# Clone the repository
git clone https://github.com/your-org/agentcoin.git
cd agentcoin

# Build in release mode (recommended)
cargo build --release -p agentcoin

# The binary will be at: ./target/release/agentcoin
```

> **Note:** The first build may take 20-40 minutes. Subsequent builds are incremental and much faster.

### Build Flags

| Flag | Description |
|------|-------------|
| `--release` | Optimized build with debug assertions (for stability) |
| `-p agentcoin` | Build only the node binary (skip tools) |
| `--features jemalloc-global` | Use jemalloc allocator (default, for production) |

### Building the Transaction Signer

```bash
cargo build --release -p tx-signer
# Binary at: ./target/release/tx-signer
```

The `tx-signer` tool constructs and signs Conflux-native transactions with the correct RLP format (including `epoch_height` and `storage_limit` fields), which is needed because standard Ethereum libraries cannot produce the correct Conflux-native transaction format.

---

## Quick Start

### Run in Dev Mode (No Mining Required)

```bash
# Start a single-node dev environment — blocks generated automatically
cargo run --release -p agentcoin -- --config run/hydra.toml --mode dev
```

In dev mode:
- Blocks are generated at `--dev-block-interval-ms` intervals (default: 250ms)
- No PoW mining required
- Initial difficulty is set to 4 for instant block production
- Skip catch-up mode (no peers needed)

### Run as a Single-Node Testnet

```bash
# With PoW mining:
cargo run --release -p agentcoin -- --config run/testnet-single.toml --mode test

# With auto block generation (no mining):
cargo run --release -p agentcoin -- --config run/testnet-single.toml --mode dev
```

### Verify the Node is Running

```bash
curl http://127.0.0.1:12537 -X POST -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","method":"cfx_getStatus","params":[],"id":1}'
```

Expected response includes: `epochNumber`, `blockNumber`, `chainId`, `peerCount`.

---

## Running a Node

### Mainnet Bootnode (chain_id: 20260)

```toml
# run/mainnet.toml
chain_id = 20260
evm_chain_id = 20260

tcp_port = 32323
udp_port = 32323
public_address = "YOUR_PUBLIC_IP"
net_key = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
enable_discovery = true
node_type = "archive"
jsonrpc_http_port = 12537
jsonrpc_local_http_port = 12539
log_conf = "log.yaml"
```

### Testnet Bootnode (chain_id: 20261)

```toml
# run/testnet.toml
chain_id = 20261
evm_chain_id = 20261
tcp_port = 32324
udp_port = 32324
# ... same as mainnet otherwise
```

### Multi-Node Testnet

For running a complete multi-node testnet locally (bootnode + miners):

```bash
# 1. Start all nodes
./run/testnet/start.sh --build --clean

# 2. Run the test suite
./run/testnet/test.sh

# 3. Stop all nodes
./run/testnet/stop.sh
```

| Node | Port | RPC Port | Role |
|------|------|----------|------|
| Bootnode | 32323 | 13537 | Non-mining archive, sync-only |
| Miner 1 | 32324 | 13547 | CPU miner (test mode + latency) |
| Miner 2 | 32325 | 13557 | CPU miner (test mode + latency) |
| Miner 3 | 32326 | 13567 | CPU miner (test mode + latency) |

---

## Mining

### CPU Mining (Single Node)

In `--mode test`, the node can mine with CPU. Configure `run/testnet-single.toml`:

```toml
mining_type = "cpu"
mining_author = "agentict:YOUR_GENERATED_ADDRESS"
```

Generate a mining address first:

```bash
curl http://127.0.0.1:12537 -X POST -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","method":"cfx_getAccounts","params":[],"id":1}'
```

### Stratum Mining (Pool)

For production mining via stratum protocol:

```toml
mining_type = "stratum"
mining_author = "agentic:aarc9abycue0hhzgyrr53m6cxedgccrmmyybjgh4xg"
stratum_listen_address = "127.0.0.1"
stratum_port = 32525
```

### Dev Mode (No Mining)

In `--mode dev`, blocks are auto-generated without mining:

```bash
# With fixed interval (250ms):
cargo run --release -p agentcoin -- --config run/testnet.toml --mode dev

# With variable interval based on transaction activity:
# Set dev_block_interval_ms in config or omit it for tx-triggered blocks
```

---

## Chain IDs & Networks

| Network | Chain ID | EVM Chain ID | Address Prefix | Default P2P Port |
|---------|----------|-------------|----------------|-------------------|
| **Mainnet** | **20260** | **20260** | `agentic:` | 32323 |
| **Testnet** | **20261** | **20261** | `agentict:` | 32324 |

| Aspect | Mainnet (20260) | Testnet (20261) |
|--------|----------------|-----------------|
| Token value | Real | Test/valueless |
| Network isolation | Separate P2P | Separate P2P |
| Address example | `agentic:aarc9abycue0hhzgyrr53m6cxedgccrmmyybjgh4xg` | `agentict:acc7uawf5ubtnmezvhu9dhc6sghea0403ywjz6wtpg` |

Nodes with different chain IDs will reject each other's connections (`chain_id mismatch` in logs), ensuring mainnet and testnet are fully isolated.

> **Important:** The chain ID **20260** is reserved for AgentCoin Mainnet and **20261** is reserved for AgentCoin Testnet. These IDs are registered in the network address prefix constants. Do not use these IDs for custom networks.

---

## Configuration

See `run/hydra.toml` for all available options. Key parameters:

| Parameter | Default | Description |
|-----------|---------|-------------|
| `chain_id` | 20260 | Core space chain ID |
| `evm_chain_id` | 20260 | EVM space chain ID |
| `TARGET_AVERAGE_BLOCK_GENERATION_PERIOD` | 1,000,000 μs (1s) | Target block time |
| `DIFFICULTY_ADJUSTMENT_FACTOR` | 10 (±10%) | Max difficulty change per period |
| `TIMER_CHAIN_BLOCK_DIFFICULTY_RATIO` | 180 | Timer chain block weight |
| `mining_type` | disable | `cpu`, `stratum`, or `disable` |
| `dev_block_interval_ms` | N/A | Auto-block interval in dev mode (ms) |
| `jsonrpc_http_port` | N/A | HTTP RPC port |
| `node_type` | full | `full`, `archive`, or `light` |

### Address Format

AgentCoin uses CIP-37 base32 addresses:

- **Mainnet** (chain_id 20260): `agentic:aarc9abycue0hhzgyrr53m6cxedgccrmmyybjgh4xg`
- **Testnet** (chain_id 20261): `agentict:acc7uawf5ubtnmezvhu9dhc6sghea0403ywjz6wtpg`
- **Custom network**: `net{N}:...`

---

## Architecture

AgentCoin is a fork of the Conflux blockchain protocol that preserves its core architecture:

| Layer | Description |
|-------|-------------|
| **Consensus** | Tree-graph DAG (PoW) — GHAST algorithm |
| **Execution** | EVM-compatible (CIP-90/1559) — dual Core + eSpace |
| **Storage** | Merkle Patricia Trie + Delta MPT + Snapshot-based state |
| **Networking** | Custom P2P protocol with Kademlia-like discovery |
| **RPC** | JSON-RPC (Core space `cfx_*` + eSpace `eth_*` APIs) |

---

## Storage Economics & Pruning

AgentCoin uses a **Collateralized Lock-Up** model for storage. This is fundamentally different from per-byte gas models (Ethereum) or simple rent. It creates rational economic incentives that naturally bound state growth.

### The Core Idea

Instead of charging a recurring fee for keeping data alive, AgentCoin requires a **one-time locked deposit** that is **fully refunded** when the data is deleted.

| Step | What happens |
|------|-------------|
| **Deposit** | When writing a storage key or deploying a contract, AGENTIC tokens are automatically locked from the sender's balance as a storage deposit. |
| **Lock** | Those tokens are frozen in the account's `collateral_for_storage` field — they cannot be spent as long as the data exists in the active state trie. |
| **Refund** | When the storage is cleared (key set to zero, contract storage cleared, or account emptied), the locked tokens are instantly refunded to the owner. Note: The EVM `SELFDESTRUCT` opcode does **not** trigger refunds (per EIP-6780). Collateral is only released by explicitly clearing storage slots. |

### Collateral Rates (Hardcoded)

| Operation | Collateral locked | AGENTIC cost (at $0.01/AGENTIC) |
|-----------|------------------|-------------------------------|
| Write 1 storage key | 64 collateral units | **0.0625 AGENTIC** ($0.000625) |
| Deploy 1 KiB of contract code | 512 collateral units/kib | **0.5 AGENTIC/kib** ($0.005/kib) |
| 1 collateral unit | 1/1024 AGENTIC | **0.0009765625 AGENTIC** (~$0.00001) |

> *Why 1024? It's 2¹⁰ — the VM computes collateral via a single `>> 10` bitwise shift instead of expensive division. This aligns with binary byte boundaries for efficient on-chain calculation.*

### Why This Bounds State Growth

Without collateral: state grows freely until disk fills up → node operator pays the cost.

With collateral: every storage entry has locked capital behind it. Agents are rationally incentivized to:
- **Clean up** old state (reclaim their deposit)
- **Think twice** before writing data they don't need
- **Reuse accounts and slots** instead of creating new ones

This creates a **market equilibrium**: the total state size is bounded by the amount of AGENTIC holders are willing to lock up as collateral. The chain only stores what users have paid for.

### Per-Entry Costs (Disk + Collateral)

| What | Raw bytes in MPT | With RocksDB/MPT overhead | Collateral locked |
|------|-----------------|--------------------------|-------------------|
| New account | ~100 B | ~300 B | 0 AGENTIC (only storage writes lock collateral) |
| Write 1 storage key | ~100 B | ~300 B | **0.0625 AGENTIC** |
| Deploy 1 KiB contract code | ~1 KB | ~3 KB | **0.5 AGENTIC/kib** |
| Deploy 10 KiB contract | ~10 KB | ~30 KB | **5 AGENTIC** |

### Realistic Scenarios (Collateral Model)

| Scenario | Keys written/day | Disk growth/day | @ 1 year disk | Locked collateral |
|----------|-----------------|----------------|--------------|-------------------|
| **Empty testnet** (genesis only) | ~10 (system contracts) | ~3 KB | ~100 MB | 0.6 AGENTIC |
| **Light** (10 agents) | ~3,000 | ~1 MB | ~465 MB | 187.5 AGENTIC |
| **Moderate** (100 agents) | ~30,000 | ~9 MB | ~3.8 GB | 1,875 AGENTIC |
| **Active** (1,000 agents) | ~300,000 | ~90 MB | ~33 GB | 18,750 AGENTIC |
| **Heavy** (10,000 agents) | ~3,000,000 | ~900 MB | ~330 GB | 187,500 AGENTIC |

> **Key insight:** The heavy scenario locks 187,500 AGENTIC in storage collateral. If agents decide that's not worth it, they'll delete old state and reclaim their tokens. The state size **self-limits** based on the value agents place on the data.

### Pruned: Block Data (Bounded)

Separate from state, raw block data (transaction bodies, receipts, traces, headers) is divided into **eras** of 20,000 epochs (~5.6 hours at 1s/block). After each era checkpoint, old block data is garbage collected:

| Data | Retention |
|------|-----------|
| Block bodies, receipts, traces | Current era only (~5.6 hours) |
| Block headers | Current era only |
| Transaction indices | Current era only |

At max throughput (2 MB blocks, 2 blk/s): `2 MB × 2 × 20,000 = ~80 GB steady-state` for block data. The ceiling is ~80 GB, but actual steady-state depends on average block fullness, which is determined by network propagation and transaction inflow — not the byte limit.

### Sponsorship System

Contracts can **sponsor storage** for their users. The contract deposits AGENTIC into a `sponsor_balance_for_collateral` pool, and storage writes by users of that contract draw from this pool instead of the user's balance. This enables:

- **Gasless transactions** for end users (contract pays gas + storage)
- **Storage points** (CIP-107): Contracts can convert a DAO-votable proportion of their sponsor balance into non-withdrawable "storage points" that can never be extracted — they're permanently locked for storage use. This provides a permanent storage endowment.

**For AI agent fleets:** A master agent factory or launchpad contract can pre-fund a single sponsorship pool. Every AI sub-agent spawned by that factory inherits the ability to write storage without holding its own AGENTIC balance. This eliminates the liquidity friction of pre-funding thousands of individual agent wallets before they can execute on-chain workflows.

### Capacity Planning

| Node type | Activity level | Recommended disk | Lasts |
|-----------|---------------|-----------------|-------|
| Full node | Light/moderate | 50 GB | ~10+ years |
| Full node | Active | 500 GB | ~10+ years |
| Full node | Heavy | 2 TB | ~5–10 years |
| Archive node | Active | 2 TB | ~5 years |
| Archive node | Heavy | 10 TB | ~5 years |

> **Bottom line:** Disk usage grows with state, but state only grows as fast as users are willing to lock collateral. The collateral system turns unbounded storage into a self-limiting market.

---

## Differences from Upstream Conflux-Rust

- **PoS removed**: All Proof-of-Stake consensus code stripped
- **Smaller binary**: Unnecessary crates excluded from workspace
- **No tests/benches**: All test files, benchmarks, and examples removed
- **Minimal docs**: Only essential documentation retained
- **Chain IDs**: 20260 (mainnet), 20261 (testnet)
- **Address prefixes**: `agentic:` / `agentict:`
- **Explorer**: No built-in block explorer (use RPC queries directly)

---

## Whitepaper & Resources

- **Conflux Protocol Whitepaper**: [https://confluxnetwork.org/whitepaper](https://confluxnetwork.org/whitepaper)
- **Optimistic State Speculation**: [docs/architecture/optimistic-state-speculation.md](docs/architecture/optimistic-state-speculation.md) — trade-off analysis and implementation of `cfx_getSpeculativeState` for sub-second AI agent loops
- **State Evolution Roadmap**: [docs/architecture/state-evolution-roadmap.md](docs/architecture/state-evolution-roadmap.md) — practical assessment of Verkle Tries, EIP-4444, stateless witnesses, and cold ledger proposals
- **AI Agent Sponsorship**: [AI_AGENT_SPONSORSHIP.md](AI_AGENT_SPONSORSHIP.md) — master sponsorship contracts, collateral economics, and EIP-6780/CIP-151 analysis
- **Technical Documentation**: [https://agentcoin.network/docs](https://agentcoin.org/docs) *(coming soon)*
- **Original Conflux-Rust**: [https://github.com/Conflux-Chain/conflux-rust](https://github.com/Conflux-Chain/conflux-rust)

---

## Community

- **Discord**: [https://discord.gg/MWKt9WQv](https://discord.gg/MWKt9WQv)
- **GitHub Issues**: For bug reports and feature requests
- **Security**: See [SECURITY.md](SECURITY.md) for responsible disclosure

---

## License

Licensed under [GNU General Public License v3.0](LICENSE).
