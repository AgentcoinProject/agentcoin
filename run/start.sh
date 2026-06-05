ulimit -n 65535
export RUST_BACKTRACE=1
./agentcoin --config hydra.toml 2> stderr.txt
