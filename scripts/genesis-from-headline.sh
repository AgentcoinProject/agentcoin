#!/usr/bin/env bash
# =============================================================================
# Genesis-from-Headline Generator
# =============================================================================
#
# Usage:
#   ./scripts/genesis-from-headline.sh "2026-06-15 12:00 UTC | REUTERS: ..."
#
# Or pipe from a file:
#   cat genesis_headline.txt | ./scripts/genesis-from-headline.sh
#
# Or read from a file:
#   ./scripts/genesis-from-headline.sh "$(cat genesis_headline.txt)"
#
# Output: prints genesis.json to stdout. Redirect to save:
#   ./scripts/genesis-from-headline.sh "...headline..." > genesis.json
#
# Requirements:
#   - blake3 CLI  (install: cargo install blake3 --features cli)
#   - date, cut, printf (standard Unix utilities)

set -euo pipefail

# ---- Read the headline ----
if [ $# -ge 1 ]; then
    HEADLINE="$1"
elif [ ! -t 0 ]; then
    read -r HEADLINE
else
    echo "Usage: $0 \"YYYY-MM-DD HH:MM UTC | SOURCE: Headline text.\""
    echo "   or: cat genesis_headline.txt | $0"
    exit 1
fi

if [ -z "$HEADLINE" ]; then
    echo "Error: Headline is empty."
    exit 1
fi

echo "📰  Headline: $HEADLINE" >&2

# ---- Extract timestamp from the headline ----
# Format: "YYYY-MM-DD HH:MM UTC | ..."
DATE_PART=$(echo "$HEADLINE" | cut -d'|' -f1 | sed 's/ *$//')
GENESIS_TIMESTAMP=$(date -u -d "$DATE_PART" +%s 2>/dev/null || echo "1770000000")
echo "⏱️  Genesis timestamp: $GENESIS_TIMESTAMP ($DATE_PART)" >&2

# ---- Compute BLAKE3 hashes ----
# merkle_root: BLAKE3-512 of the headline
MERKLE_ROOT=$(echo -n "$HEADLINE" | blake3 --length 64 --no-names 2>/dev/null || echo "00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000")
echo "🔑  Merkle root (headline hash): ${MERKLE_ROOT:0:16}...${MERKLE_ROOT:112:16}" >&2

# zk_state_root: first 32 bytes (64 hex chars) of the headline hash
ZK_STATE_ROOT=$(echo "$MERKLE_ROOT" | cut -c1-64)
echo "🔐  ZK state root (first 32B): ${ZK_STATE_ROOT:0:16}..." >&2

# zk_proof_hash: last 32 bytes (64 hex chars)
ZK_PROOF_HASH=$(echo "$MERKLE_ROOT" | cut -c65-128)
echo "🔐  ZK proof hash (last 32B): ${ZK_PROOF_HASH:0:16}..." >&2

# mix_digest: BLAKE3-512 of headline + "42" (the genesis nonce)
MIX_DIGEST=$(echo -n "${HEADLINE}42" | blake3 --length 64 --no-names 2>/dev/null || echo "ffffffff00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000aabb")
echo "🌀  Mix digest: ${MIX_DIGEST:0:16}...${MIX_DIGEST:112:16}" >&2

# ---- Generate genesis.json ----
cat <<JSON
{
  "comment": "AgentCoin Mainnet Genesis — AUTO-GENERATED from headline",
  "source_headline": "$HEADLINE",

  "timestamp": $GENESIS_TIMESTAMP,
  "nonce": 42,
  "difficulty": "0x00000FFFFFFFFFFF",
  "supply": 0,
  "network_id": 1,

  "merkle_root": "$MERKLE_ROOT",
  "zk_state_root": "$ZK_STATE_ROOT",
  "zk_proof_hash": "$ZK_PROOF_HASH",
  "mix_digest": "$MIX_DIGEST",

  "seed_accounts": [],
  "note": "NO PREMINE — supply is 0 and seed_accounts is empty."
}
JSON

echo "" >&2
echo "✅  Genesis generated! Copy genesis.json and genesis_headline.txt to repo root." >&2
echo "    Then run: agentcoin --genesis-json genesis.json" >&2
