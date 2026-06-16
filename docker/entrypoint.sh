#!/bin/bash
# =============================================================================
# AgentCoin Node Entrypoint
# =============================================================================
# 
# This script:
#   - Detects if the container is running as a bootnode vs. a regular node
#   - Uses the BOOTNODE_ADDR env var if set (from docker-compose or -e flag)
#   - Falls back to --bootnode CLI arg if provided
#   - Starts the agentcoin binary with the correct flags
#
# Bootnode detection rules (in priority order):
#   1. If BOOTNODE_ADDR env var is empty or "self" → this IS the bootnode
#   2. If BOOTNODE_ADDR env var matches this container's P2P address → bootnode
#   3. Otherwise → regular node connecting to BOOTNODE_ADDR
#
# For the global network:
#   - The first ever bootnode starts without --bootnode flag
#   - Subsequent bootnodes connect to the first bootnode
#   - Regular nodes can connect to any bootnode

set -euo pipefail

# Defaults
P2P_PORT="${P2P_PORT:-13000}"
P2P_ADDR="${P2P_ADDR:-0.0.0.0:${P2P_PORT}}"
API_ADDR="${API_ADDR:-0.0.0.0:8080}"
BOOTNODE_ADDR="${BOOTNODE_ADDR:-}"
MINE="${MINE:-false}"
MINE_INTERVAL="${MINE_INTERVAL:-1}"
DIFFICULTY="${DIFFICULTY:-}"
CACHE_MB="${CACHE_MB:-0}"
GENESIS_SUPPLY="${GENESIS_SUPPLY:-21000000000000000}"
BOOTNODE_LIST="${BOOTNODE_LIST:-/agentcoin/bootnode_list.txt}"

# Build the agentcoin command
ARGS=()

# P2P address
ARGS+=(--p2p-addr "${P2P_ADDR}")

# API address
ARGS+=(--api-addr "${API_ADDR}")

# Bootnode logic
if [ -n "${BOOTNODE_ADDR}" ] && [ "${BOOTNODE_ADDR}" != "self" ]; then
    ARGS+=(--bootnode "${BOOTNODE_ADDR}")
    echo "[entrypoint] Connecting to bootnode: ${BOOTNODE_ADDR}"
else
    echo "[entrypoint] Starting as GENESIS BOOTNODE (no --bootnode flag)"
fi

# Optional flags
if [ "${MINE}" = "true" ]; then
    ARGS+=(--mine)
    ARGS+=(--mine-interval "${MINE_INTERVAL}")
    echo "[entrypoint] Mining enabled (interval: ${MINE_INTERVAL}s)"
fi

if [ -n "${DIFFICULTY}" ]; then
    ARGS+=(--difficulty "${DIFFICULTY}")
fi

if [ "${CACHE_MB}" -gt 0 ]; then
    ARGS+=(--fishhash-cache-mb "${CACHE_MB}")
fi

ARGS+=(--genesis-supply "${GENESIS_SUPPLY}")
ARGS+=(--genesis-json /agentcoin/genesis.json)

# Use the bootnode list file
if [ -f "${BOOTNODE_LIST}" ]; then
    ARGS+=(--bootnode-list "${BOOTNODE_LIST}")
fi

echo "[entrypoint] Starting agentcoin with: ${ARGS[*]}"
echo ""

exec /usr/local/bin/agentcoin "${ARGS[@]}"
