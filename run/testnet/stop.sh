#!/bin/bash
# Agentcoin Multi-Node Testnet Stopper
#
# Stops all testnet nodes gracefully.

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
DATA_DIR="$ROOT_DIR/testnet_data"

echo "==> Stopping testnet nodes..."

if [ -f "$DATA_DIR/bootnode.pid" ]; then
    PID=$(cat "$DATA_DIR/bootnode.pid")
    if kill "$PID" 2>/dev/null; then
        echo "  [bootnode] Stopped (PID: $PID)"
    else
        echo "  [bootnode] Not running"
    fi
    rm -f "$DATA_DIR/bootnode.pid"
fi

for i in 1 2 3; do
    if [ -f "$DATA_DIR/miner${i}.pid" ]; then
        PID=$(cat "$DATA_DIR/miner${i}.pid")
        if kill "$PID" 2>/dev/null; then
            echo "  [miner${i}] Stopped (PID: $PID)"
        else
            echo "  [miner${i}] Not running"
        fi
        rm -f "$DATA_DIR/miner${i}.pid"
    fi
done

# Clean up generated configs
rm -f "$DATA_DIR/miner1.toml" "$DATA_DIR/miner2.toml" "$DATA_DIR/miner3.toml"

echo "==> Done"
