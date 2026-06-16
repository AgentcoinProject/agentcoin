//! JSON-RPC client for communicating with AgentCoin nodes.
//!
//! Provides methods for:
//! - Submitting L2 transactions (`submit_tx`)
//! - Querying account balances (`get_balance`)
//! - Checking node status (`status`)

use crypto_primitives::{Hash256, L2Transaction};

/// JSON-RPC client for an AgentCoin node.
///
/// # Example
///
/// ```rust,no_run
/// use agentcoin_sdk::rpc::AgentCoinRpcClient;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let client = AgentCoinRpcClient::new("http://127.0.0.1:8545");
/// let balance = client.get_balance(&[0x00u8; 32]).await?;
/// println!("Balance: {}", balance);
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct AgentCoinRpcClient {
    /// Base URL of the node's JSON-RPC endpoint.
    endpoint: String,
    /// HTTP client.
    client: reqwest::Client,
}

/// Generic JSON-RPC request envelope.
#[derive(serde::Serialize)]
struct RpcRequest<T: serde::Serialize> {
    jsonrpc: String,
    method: String,
    params: T,
    id: u64,
}

/// Generic JSON-RPC response envelope.
#[derive(serde::Deserialize)]
struct RpcResponse<R> {
    #[allow(dead_code)]
    jsonrpc: String,
    result: Option<R>,
    error: Option<RpcError>,
    #[allow(dead_code)]
    id: u64,
}

#[derive(serde::Deserialize, Debug)]
#[allow(dead_code)]
struct RpcError {
    code: i64,
    message: String,
}

impl AgentCoinRpcClient {
    /// Create a new RPC client pointing to an AgentCoin node.
    ///
    /// `endpoint` should be the full URL of the node's HTTP JSON-RPC endpoint,
    /// e.g., `http://127.0.0.1:8545` or `https://node.agentcoin.org/rpc`.
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            client: reqwest::Client::new(),
        }
    }

    /// Submit a signed L2 transaction to the node.
    ///
    /// Returns the transaction hash (32 bytes) on acceptance.
    pub async fn submit_tx(&self, tx: L2Transaction) -> Result<Hash256, String> {
        let response: RpcResponse<String> = self
            .call("agentcoin_submitTx", vec![tx])
            .await?;

        let hex_str = response
            .result
            .ok_or_else(|| format!("RPC error: {:?}", response.error))?;

        let bytes = hex::decode(hex_str.trim_start_matches("0x"))
            .map_err(|e| format!("Hex decode: {}", e))?;

        if bytes.len() != 32 {
            return Err(format!(
                "Expected 32-byte tx hash, got {} bytes",
                bytes.len()
            ));
        }

        let mut hash = [0u8; 32];
        hash.copy_from_slice(&bytes);
        Ok(hash)
    }

    /// Get the balance of an account (32-byte address) in micro-tokens.
    pub async fn get_balance(&self, address: &Hash256) -> Result<u64, String> {
        let hex_addr = hex::encode(address);

        let response: RpcResponse<String> = self
            .call("agentcoin_getBalance", vec![format!("0x{}", hex_addr)])
            .await?;

        let hex_balance = response
            .result
            .ok_or_else(|| format!("RPC error: {:?}", response.error))?;

        let balance = u64::from_str_radix(
            hex_balance.trim_start_matches("0x"),
            16,
        )
        .map_err(|e| format!("Parse balance: {}", e))?;

        Ok(balance)
    }

    /// Get the current nonce for an account.
    pub async fn get_nonce(&self, address: &Hash256) -> Result<u64, String> {
        let hex_addr = hex::encode(address);

        let response: RpcResponse<String> = self
            .call("agentcoin_getNonce", vec![format!("0x{}", hex_addr)])
            .await?;

        let hex_nonce = response
            .result
            .ok_or_else(|| format!("RPC error: {:?}", response.error))?;

        let nonce = u64::from_str_radix(
            hex_nonce.trim_start_matches("0x"),
            16,
        )
        .map_err(|e| format!("Parse nonce: {}", e))?;

        Ok(nonce)
    }

    /// Get the current L2 state root from the node.
    pub async fn get_state_root(&self) -> Result<Hash256, String> {
        let response: RpcResponse<String> = self
            .call("agentcoin_stateRoot", serde_json::Value::Null)
            .await?;

        let hex_str = response
            .result
            .ok_or_else(|| format!("RPC error: {:?}", response.error))?;

        let bytes = hex::decode(hex_str.trim_start_matches("0x"))
            .map_err(|e| format!("Hex decode: {}", e))?;

        if bytes.len() != 32 {
            return Err(format!(
                "Expected 32-byte state root, got {} bytes",
                bytes.len()
            ));
        }

        let mut root = [0u8; 32];
        root.copy_from_slice(&bytes);
        Ok(root)
    }

    /// Check the node's status (returns a summary string).
    pub async fn status(&self) -> Result<String, String> {
        let response: RpcResponse<serde_json::Value> = self
            .call("agentcoin_status", serde_json::Value::Null)
            .await?;

        response
            .result
            .map(|v| v.to_string())
            .ok_or_else(|| format!("RPC error: {:?}", response.error))
    }

    // -------------------------------------------------------------------------
    // Internal helpers
    // -------------------------------------------------------------------------

    /// Send a raw JSON-RPC call.
    async fn call<P: serde::Serialize, R: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: P,
    ) -> Result<RpcResponse<R>, String> {
        let request = RpcRequest {
            jsonrpc: "2.0".to_string(),
            method: method.to_string(),
            params,
            id: 1,
        };

        let response = self
            .client
            .post(&self.endpoint)
            .json(&request)
            .send()
            .await
            .map_err(|e| format!("HTTP error: {}", e))?;

        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| format!("Read response: {}", e))?;

        if !status.is_success() {
            return Err(format!("HTTP {}: {}", status, body));
        }

        serde_json::from_str(&body)
            .map_err(|e| format!("JSON parse error: {} — body: {}", e, &body[..200.min(body.len())]))
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rpc_client_new() {
        let client = AgentCoinRpcClient::new("http://127.0.0.1:8545");
        assert_eq!(client.endpoint, "http://127.0.0.1:8545");
    }

    #[test]
    fn test_rpc_client_clone() {
        let client = AgentCoinRpcClient::new("http://127.0.0.1:8545");
        let cloned = client.clone();
        assert_eq!(cloned.endpoint, "http://127.0.0.1:8545");
    }

    // Integration tests against a running node are skipped by default.
    // Uncomment and run with a local node:
    //
    // #[tokio::test]
    // async fn test_integration_submit_tx() {
    //     let client = AgentCoinRpcClient::new("http://127.0.0.1:8545");
    //     let key = crate::key::AgentCoinKey::generate();
    //     let tx = crate::tx::TransferBuilder::new(key.public_key(), [0x99u8; 32])
    //         .amount(100)
    //         .nonce(0)
    //         .sign(&key);
    //     let hash = client.submit_tx(tx).await.unwrap();
    //     assert_ne!(hash, [0u8; 32]);
    // }
}
