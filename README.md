# Agentcoin

**A lightweight Conflux-Rust node optimized for agentic blockchain interactions.**

Agentcoin is a stripped-down fork of [Conflux-Rust](https://github.com/Conflux-Chain/conflux-rust), the Rust implementation of the Conflux blockchain protocol. It removes Proof-of-Stake (PoS) components, test files, benchmarks, documentation, and other non-essentials to create a lean, focused node for AI agents and automated systems.

## Features

- **PoW-only**: Proof-of-Work consensus only — PoS removed entirely
- **Dual-space execution**: Native (Conflux) and Ethereum (eSpace) spaces
- **High-performance**: Tree-graph DAG consensus for high throughput
- **Lean footprint**: ~70% smaller than upstream Conflux-Rust

## Getting Started

### Prerequisites

- Rust toolchain (see `rust-toolchain.toml`)
- Clang/LLVM (for RocksDB)

### Build

```bash
cargo build --release -p conflux
```

### Run

```bash
# Start a dev-mode node
cargo run --release -p conflux -- --config run/hydra.toml
```

## Architecture

Agentcoin preserves the core Conflux architecture:

| Layer | Description |
|-------|-------------|
| **Consensus** | Tree-graph DAG (PoW) |
| **Execution** | EVM-compatible (CIP-90/1559) |
| **Storage** | Merkle Patricia Trie + Delta MPT |
| **Networking** | Custom P2P protocol |
| **RPC** | JSON-RPC (Conflux + Ethereum APIs) |

## Configuration

See `run/hydra.toml` for node configuration options. Key parameters:

- `TARGET_AVERAGE_BLOCK_GENERATION_PERIOD = 1_000_000` (1s block time)
- `DIFFICULTY_ADJUSTMENT_FACTOR = 10` (±10% per adjustment)
- `TIMER_CHAIN_BLOCK_DIFFICULTY_RATIO = 240` (weight ratio)

## Differences from Upstream

- **PoS removed**: All Proof-of-Stake consensus code stripped
- **Smaller binary**: Unnecessary crates excluded from workspace
- **No tests/benches**: All test files, benchmarks, and examples removed
- **Minimal docs**: Only essential documentation retained
- **Modern dependencies**: Updated to latest Rust edition and crates

## License

Licensed under [GNU General Public License v3.0](LICENSE).
