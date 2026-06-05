# Mainnet Genesis: Headline-Seeded Block Initialization

## Why Use a Headline?

The genesis block must be **deterministic** (every node produces the same state) but also **unpredictable** (no single party can pre-mine or manipulate the initial conditions). The classic solution is to use a publicly-verifiable random beacon — something that everyone saw at the same time and nobody could have predicted in advance.

A **news headline from launch day** serves this purpose perfectly:
- **Public**: Archived by every major news outlet worldwide
- **Timestamped**: Proven to exist after a specific date/time
- **Unpredictable**: Impossible to know before the event
- **Human-verifiable**: Anyone can check the headline independently

> Ethereum used the hash of Bitcoin block 0. AgentCoin uses a BLAKE3 hash of a news headline. Same principle, simpler verification.

## Step-by-Step Instructions

### 1. Pick the Headline

On launch day, choose a **single, unambiguous headline** from a major international wire service.

**Recommended sources** (in order of preference):
1. **Reuters** — `reuters.com` — strongest editorial timestamp
2. **Associated Press** — `apnews.com`
3. **BBC News** — `bbc.com/news`
4. **The New York Times** — `nytimes.com`

**Rules for picking:**
- Must be the **top headline** at the top of the hour (e.g., 12:00 UTC)
- Must be the **exact headline text** — capitalization, punctuation, and spacing are preserved
- Must include the **source and timestamp** for reference
- Prefer **international news** over local/financial news (wider verifiability)

### 2. Canonicalize the Headline String

Take the raw headline text and normalize it:

```
Format: "YYYY-MM-DD HH:MM UTC | SOURCE: Headline text."
```

**Example:**
```
2026-06-15 12:00 UTC | REUTERS: Global quantum computing milestone reached as scientists demonstrate 1024-qubit system.
```

**Normalization rules:**
- Date in ISO 8601 (`YYYY-MM-DD`)
- Time in 24-hour UTC
- Source in UPPERCASE
- Colon + space after source
- Headline text **exactly as published**
- End with a period (`.`)

### 3. Compute the Genesis Hash

Use BLAKE3 to hash the canonicalized headline:

```bash
echo -n "2026-06-15 12:00 UTC | REUTERS: Global quantum computing milestone reached as scientists demonstrate 1024-qubit system." | blake3 --length 64 --no-names
```

This produces a **64-byte (512-bit) hash** that becomes the genesis `merkle_root`.

### 4. Derive Genesis Parameters

The 64-byte headline hash is used to derive three critical genesis fields:

#### `merkle_root` (64 bytes)
The raw BLAKE3-512 hash of the headline. This is the full 64-byte output.

#### `zk_state_root` (32 bytes)
The **first 32 bytes** of the headline hash. This becomes the initial state commitment.

```bash
echo -n "2026-06-15 12:00 UTC | REUTERS: ..." | blake3 --length 64 --no-names | cut -c1-64
```

#### `zk_proof_hash` (32 bytes)
The **last 32 bytes** of the headline hash.

```bash
echo -n "2026-06-15 12:00 UTC | REUTERS: ..." | blake3 --length 64 --no-names | cut -c65-128
```

#### `mix_digest` (64 bytes)
Hash the headline a **second time** with the nonce appended:

```bash
echo -n "2026-06-15 12:00 UTC | REUTERS: ...42" | blake3 --length 64 --no-names
```

(Because the genesis nonce is `42`.)

### 5. Update `crates/l1-consensus/src/genesis.rs`

Replace the hardcoded byte arrays in `instantiate_genesis_header()` with the computed values:

```rust
pub fn instantiate_genesis_header() -> L1BlockHeader {
    L1BlockHeader {
        parents: Vec::new(),
        merkle_root: SerdeHash512([
            // 64 bytes from step 3 — headline BLAKE3-512 hash
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            // ... (64 bytes total)
        ]),
        zk_state_root: SerdeHash256([
            // 32 bytes from step 4 — first 32 bytes of headline hash
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            // ... (32 bytes total)
        ]),
        zk_proof_hash: SerdeHash256([
            // 32 bytes from step 4 — last 32 bytes of headline hash
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            // ... (32 bytes total)
        ]),
        timestamp: GENESIS_TIMESTAMP,  // Unix timestamp of the headline
        nonce: 42,
        mix_digest: SerdeHash512([
            // 64 bytes from step 4 — rehash of headline + "42"
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            // ... (64 bytes total)
        ]),
    }
}
```

### 6. Update the Genesis Timestamp

Set `GENESIS_TIMESTAMP` to the Unix epoch of the headline publication time:

```rust
pub const GENESIS_TIMESTAMP: u64 = 1770000000; // Replace with actual timestamp
```

Convert the headline time to Unix epoch:
```bash
date -u -d "2026-06-15 12:00:00" +%s
```

### 7. Verify Locally

Every node operator must independently:

1. Read the same headline from the same source
2. Run the BLAKE3 commands above
3. Verify that the resulting hash matches the published genesis block hash
4. Only then join the network

This guarantees **trustless bootstrapping** — no single party controls the genesis.

## File: `genesis_headline.txt`

Create a file in the repository root called `genesis_headline.txt` containing the canonicalized headline:

```
2026-06-15 12:00 UTC | REUTERS: Global quantum computing milestone reached as scientists demonstrate 1024-qubit system.
```

This file should be committed to the repository so that every node can independently verify the genesis block's origin.
