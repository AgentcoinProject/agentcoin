#!/bin/bash
# Agentcoin Multi-Node Testnet Launcher
#
# Starts:
#   1 bootnode (non-mining, sync-only, port 32323, archive)
#   3 miners (CPU mining with artificial latency, ports 32324-32326)
#
# Usage:
#   ./run/testnet/start.sh          # Start all nodes
#   ./run/testnet/start.sh --build  # Build binary first, then start
#   ./run/testnet/start.sh --clean  # Clear data, then start

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
BIN="$ROOT_DIR/target/release/agentcoin"
TESTNET_DIR="$ROOT_DIR/run/testnet"
DATA_DIR="$ROOT_DIR/testnet_data"

# Parse flags
BUILD=false
CLEAN=false
for arg in "$@"; do
    case "$arg" in
        --build) BUILD=true ;;
        --clean) CLEAN=true ;;
    esac
done

if $BUILD; then
    echo "==> Building agentcoin binary..."
    cd "$ROOT_DIR"
    cargo build --release -p agentcoin
fi

if $CLEAN; then
    echo "==> Cleaning old testnet data..."
    rm -rf "$DATA_DIR"
fi

# Create data directories
mkdir -p "$DATA_DIR/bootnode"
mkdir -p "$DATA_DIR/miner1"
mkdir -p "$DATA_DIR/miner2"
mkdir -p "$DATA_DIR/miner3"
mkdir -p "$DATA_DIR/logs"

# Generate a deterministic bootnode key on first run
BOOTNODE_KEY_FILE="$DATA_DIR/bootnode_key.txt"
if [ ! -f "$BOOTNODE_KEY_FILE" ]; then
    # Generate a random 64-char hex key using openssl
    openssl rand -hex 32 > "$BOOTNODE_KEY_FILE" 2>/dev/null || \
    python3 -c "import secrets; print(secrets.token_hex(32))" > "$BOOTNODE_KEY_FILE" 2>/dev/null || \
    head -c 64 < /dev/urandom > "$BOOTNODE_KEY_FILE"
    echo "  Generated new bootnode key"
fi
BOOTNODE_KEY=$(cat "$BOOTNODE_KEY_FILE")

# Generate deterministic miner keys (so miner identities persist across restarts)
for i in 1 2 3; do
    KEY_FILE="$DATA_DIR/miner${i}_key.txt"
    if [ ! -f "$KEY_FILE" ]; then
        openssl rand -hex 32 > "$KEY_FILE" 2>/dev/null || \
        python3 -c "import secrets; print(secrets.token_hex(32))" > "$KEY_FILE" 2>/dev/null || \
        head -c 64 < /dev/urandom > "$KEY_FILE"
    fi
done

# Function to write a miner config from template
write_miner_config() {
    local id=$1
    local tcp_port=$2
    local rpc_port=$3
    local local_rpc_port=$4
    local ws_port=$5
    local bootnode_url=$6
    
    sed -e "s/{NODE_ID}/miner${id}/g" \
        -e "s/{PORT}/${tcp_port}/g" \
        -e "s/{RPC_PORT}/${rpc_port}/g" \
        -e "s/{LOCAL_RPC_PORT}/${local_rpc_port}/g" \
        -e "s/{WS_PORT}/${ws_port}/g" \
        -e "s|{BOOTNODE}|${bootnode_url}|g" \
        "$TESTNET_DIR/miner.toml" > "$DATA_DIR/miner${id}.toml"
}

echo "==> Starting testnet nodes..."
echo ""

# ---------------------------------------------------------------
# 1) Start Bootnode (non-mining, archive, sync-only)
# ---------------------------------------------------------------
echo "  [bootnode] Starting on port 32323 (RPC: 13537)..."    $BIN \
        --config "$TESTNET_DIR/bootnode.toml" \
        --net-key "$BOOTNODE_KEY" \
        &> "$DATA_DIR/logs/bootnode.log" \
        &
    BOOTNODE_PID=$!
echo "$BOOTNODE_PID" > "$DATA_DIR/bootnode.pid"
echo "    PID: $BOOTNODE_PID"

# Wait for bootnode to start and extract its Node ID
echo "  [bootnode] Waiting for Node ID..."
sleep 8

# Try to extract node ID from logs (Rust log crate writes to stdout via log.yaml)
NODE_ID=""
NODE_ID_LOG=$(grep -i "Self node id" "$DATA_DIR/logs/bootnode.log" 2>/dev/null | head -1)
if [ -n "$NODE_ID_LOG" ]; then
    NODE_ID=$(echo "$NODE_ID_LOG" | sed 's/.*Self node id: 0x//' | tr -d '\n' | head -c 128)
    echo "  [bootnode] Node ID extracted from logs"
fi

# If log file didn't have it, check the agentcoin.log (log.yaml default path)
if [ -z "$NODE_ID" ]; then
    NODE_ID_LOG=$(grep -i "Self node id" "$ROOT_DIR/log/agentcoin.log" 2>/dev/null | tail -1)
    if [ -n "$NODE_ID_LOG" ]; then
        NODE_ID=$(echo "$NODE_ID_LOG" | sed 's/.*Self node id: 0x//' | tr -d '\n' | head -c 128)
        echo "  [bootnode] Node ID extracted from agentcoin.log"
    fi
fi

# If we still don't have it, use a placeholder and tell user
if [ -z "$NODE_ID" ]; then
    echo "  [bootnode] Could not auto-detect Node ID."
    echo "  [bootnode] Check $DATA_DIR/logs/bootnode.log for the node ID."
    echo "  [bootnode] Then update miner configs manually."
    BOOTNODE_URL="cfxnode://PLACEHOLDER_NODE_ID@127.0.0.1:32323"
else
    BOOTNODE_URL="cfxnode://${NODE_ID}@127.0.0.1:32323"
    echo "  [bootnode] Node ID detected: ${NODE_ID:0:16}..."
fi

# ---------------------------------------------------------------
# 2) Start Miners (CPU mining, test mode with latency)
# ---------------------------------------------------------------
echo ""

# Miner ports: 32324-32326, RPC: 13547-13549, WS: 13545-13547
for i in 1 2 3; do
    TCP_PORT=$((32323 + i))
    RPC_PORT=$((13537 + i * 10))
    LOCAL_RPC=$((13538 + i * 10))
    WS_PORT=$((13535 + i * 10))
    KEY=$(cat "$DATA_DIR/miner${i}_key.txt")
    
    write_miner_config "$i" "$TCP_PORT" "$RPC_PORT" "$LOCAL_RPC" "$WS_PORT" "$BOOTNODE_URL"
    
    echo "  [miner${i}] Starting on port ${TCP_PORT} (RPC: ${RPC_PORT})..."
    $BIN \
        --config "$DATA_DIR/miner${i}.toml" \
        --net-key "$KEY" \
        --mode test \
        &> "$DATA_DIR/logs/miner${i}.log" \
        &
    MINER_PID=$!
    echo "$MINER_PID" > "$DATA_DIR/miner${i}.pid"
    echo "    PID: $MINER_PID"
done

echo ""
echo "============================================="
echo "  Testnet Launched!"
echo "============================================="
echo ""
echo "  Bootnode: http://127.0.0.1:13537"
echo "  Miner 1:  http://127.0.0.1:13547"
echo "  Miner 2:  http://127.0.0.1:13557"
echo "  Miner 3:  http://127.0.0.1:13567"
echo ""
echo "  Logs:     $DATA_DIR/logs/"
echo "  Data:     $DATA_DIR/"
echo ""
echo "  To stop:  ./run/testnet/stop.sh"
echo "  To test:  ./run/testnet/test.sh"
echo "============================================="
