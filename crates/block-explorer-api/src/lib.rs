use axum::{extract::Path, routing::get, Json, Router};
use scylla::Session;
use serde::Serialize;
use std::sync::Arc;

pub mod ingestion;

/// Response shape returned to block explorer frontend clients.
#[derive(Serialize)]
pub struct WebBlockResponse {
    pub block_hash: String,
    pub epoch_slot: i64,
    pub parents: Vec<String>,
    pub zk_state_root: String,
}

/// Shared application state held across all HTTP handlers.
struct AppState {
    session: Option<Session>,
}

/// Start the block explorer HTTP API server on the given address.
///
/// Connects to ScyllaDB and serves block data queries via REST.
pub async fn serve_block_explorer(addr: &str) -> Result<(), String> {
    // Attempt to connect to ScyllaDB — fall back to stub mode on failure.
    let session = match scylla::SessionBuilder::new()
        .known_node("127.0.0.1:9042")
        .build()
        .await
    {
        Ok(s) => {
            println!("  🗄️  Connected to ScyllaDB at 127.0.0.1:9042");
            Some(s)
        }
        Err(e) => {
            eprintln!("  ⚠️  ScyllaDB not available ({}), running in stub mode", e);
            None
        }
    };

    let shared_state = Arc::new(AppState { session });

    let app = Router::new()
        .route("/api/block/:slot/:hash", get(get_block_handler))
        .with_state(shared_state);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Failed to bind to {}: {}", addr, e))?;

    println!("  📡  Block Explorer API: http://{}", addr);
    axum::serve(listener, app)
        .await
        .map_err(|e| format!("Server error: {}", e))?;

    Ok(())
}

/// Handle GET /api/block/:slot/:hash — look up a block by epoch slot and hash.
async fn get_block_handler(
    Path((slot, hash_hex)): Path<(i64, String)>,
    state: axum::extract::State<Arc<AppState>>,
) -> Json<Option<WebBlockResponse>> {
    let target_hash_bytes = match hex::decode(&hash_hex) {
        Ok(b) => b,
        Err(_) => return Json(None),
    };

    let session = match &state.session {
        Some(s) => s,
        None => return Json(None),
    };

    // Build and execute the query using the public API.
    let query = "SELECT parent_hashes, zk_state_root \
                 FROM l1_dag_ledger.blocks_summary \
                 WHERE logical_epoch_slot = ? AND block_hash_id = ?";

    let query_result = session
        .query_unpaged(query, (slot, target_hash_bytes))
        .await;

    match query_result {
        Ok(query_result) => {
            // rows() returns Result<Vec<Row>, RowsExpectedError>
            let rows = match query_result.rows() {
                Ok(rows) => rows,
                _ => return Json(None),
            };

            if let Some(row) = rows.into_iter().next() {
                // Extract parent hashes (list type) and state root (blob)
                use scylla::frame::response::result::CqlValue;

                let raw_parents: Vec<Vec<u8>> = match row.columns[0].as_ref() {
                    Some(CqlValue::List(list)) => list
                        .iter()
                        .filter_map(|v| {
                            if let CqlValue::Blob(b) = v {
                                Some(b.clone())
                            } else {
                                None
                            }
                        })
                        .collect(),
                    _ => return Json(None),
                };

                let raw_state_root: Vec<u8> = match row.columns[1].as_ref() {
                    Some(CqlValue::Blob(b)) => b.clone(),
                    _ => return Json(None),
                };

                return Json(Some(WebBlockResponse {
                    block_hash: hash_hex,
                    epoch_slot: slot,
                    parents: raw_parents.iter().map(|p| hex::encode(p)).collect(),
                    zk_state_root: hex::encode(raw_state_root),
                }));
            }
            Json(None)
        }
        Err(_) => Json(None),
    }
}
