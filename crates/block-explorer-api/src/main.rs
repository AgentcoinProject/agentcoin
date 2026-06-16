/// Block Explorer API server entry point.
///
/// This binary spawns the HTTP API server. It can also be spawned
/// programmatically via `block_explorer_api::serve_block_explorer()`.
#[tokio::main]
async fn main() {
    let addr = "0.0.0.0:8080";
    println!("🚀 Starting Block Explorer API on http://{}", addr);
    if let Err(e) = block_explorer_api::serve_block_explorer(addr).await {
        eprintln!("❌ Block Explorer API failed: {}", e);
        std::process::exit(1);
    }
}
