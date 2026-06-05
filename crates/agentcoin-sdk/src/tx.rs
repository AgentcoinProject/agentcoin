//! Transaction construction and signing for AgentCoin L2.
//!
//! Provides a builder pattern for creating [`crypto_primitives::L2Transaction`]
//! objects with proper signing, and utilities for inspecting transaction contents.

use crate::key::AgentCoinKey;
use crypto_primitives::{AddressType, Hash256, L2Transaction};

// =============================================================================
// TransferBuilder
// =============================================================================

/// Builder for constructing and signing L2 transfer transactions.
///
/// # Example (Ed25519)
///
/// ```rust,no_run
/// use agentcoin_sdk::key::AgentCoinKey;
/// use agentcoin_sdk::tx::TransferBuilder;
///
/// let key = AgentCoinKey::generate();
/// let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
///     .amount(500)
///     .nonce(1)
///     .data(b"hello".to_vec())
///     .sign(&key);
///
/// assert_eq!(tx.amount, 500);
/// ```
///
/// # Example (ML-DSA-65 PQC)
///
/// ```rust,no_run
/// use agentcoin_sdk::key::AgentCoinKey;
/// use agentcoin_sdk::tx::TransferBuilder;
///
/// let key = AgentCoinKey::generate_pqc();
/// let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
///     .amount(500)
///     .nonce(0)
///     .sign(&key);
///
/// assert_eq!(tx.amount, 500);
/// ```
pub struct TransferBuilder {
    sender: [u8; 32],
    recipient: [u8; 32],
    amount: u64,
    nonce: u64,
    data: Vec<u8>,
    /// Whether to use PQC signing mode (stores sig in pqc_signature).
    #[allow(dead_code)]
    pqc_mode: bool,
}

impl TransferBuilder {
    /// Start building a transaction from `sender` to `recipient`.
    /// Both are 32-byte addresses.
    ///
    /// For Ed25519 keys, use `key.address()` as the sender.
    /// For ML-DSA-65 keys, use `key.address()` as the sender.
    pub fn new(sender: &Hash256, recipient: [u8; 32]) -> Self {
        Self {
            sender: *sender,
            recipient,
            amount: 0,
            nonce: 0,
            data: Vec::new(),
            pqc_mode: false,
        }
    }

    /// Set the transfer amount in micro-tokens.
    pub fn amount(mut self, amount: u64) -> Self {
        self.amount = amount;
        self
    }

    /// Set the account nonce (must match the sender's current nonce on-chain).
    pub fn nonce(mut self, nonce: u64) -> Self {
        self.nonce = nonce;
        self
    }

    /// Set optional calldata for smart contract interactions.
    pub fn data(mut self, data: Vec<u8>) -> Self {
        self.data = data;
        self
    }

    /// Build the transaction without signing.
    /// Use [`sign`] or [`sign_pqc`] instead unless you intend to set the signature manually.
    pub fn build(self) -> L2Transaction {
        L2Transaction::new_with_data(
            self.sender,
            self.recipient,
            self.amount,
            self.nonce,
            self.data,
            [0u8; 64],
        )
    }

    /// Build and sign the transaction using the provided key.
    ///
    /// This:
    /// 1. Detects the key type (Ed25519 or ML-DSA-65)
    /// 2. Creates the canonical signing message via `L2Transaction::signing_message()`
    /// 3. Signs it with the appropriate algorithm
    /// 4. Returns the fully populated `L2Transaction`
    ///
    /// For Ed25519 keys, the 64-byte signature is stored in `tx.signature` and
    /// the sender is the raw 32-byte Ed25519 public key.
    /// For ML-DSA-65 keys, the variable-length signature is stored in `tx.pqc_signature`
    /// and the sender is the 32-byte derived PQC address.
    pub fn sign(self, key: &AgentCoinKey) -> L2Transaction {
        match key {
            AgentCoinKey::Ed25519 { .. } => {
                // Ed25519: sender MUST be the raw 32-byte public key because
                // the execution engine uses VerifyingKey::from_bytes(sender_bytes).
                let pk_bytes = key.public_key();
                let mut sender = [0u8; 32];
                sender.copy_from_slice(&pk_bytes);

                let mut tx = L2Transaction::new_with_data(
                    sender, self.recipient, self.amount, self.nonce, self.data, [0u8; 64],
                );
                let message = tx.signing_message();
                let sig_bytes = key.sign(&message);
                // Ed25519 sig is 64 bytes
                let mut sig_arr = [0u8; 64];
                sig_arr.copy_from_slice(&sig_bytes[..64]);
                tx.signature = crypto_primitives::SerdeHash512(sig_arr);
                tx
            }
            AgentCoinKey::Mldsa65 { .. } => {
                // ML-DSA-65: sender is the 32-byte derived address.
                // The execution engine checks derive_mldsa65_address(pqc_pk) == sender.
                let sender = *key.address();
                // Build with PQC fields
                let pk = key.public_key();
                let mut tx = L2Transaction::new_full(
                    sender, self.recipient, self.amount, self.nonce, self.data,
                    [0u8; 64], AddressType::Mldsa65, 0, pk,
                );
                let message = tx.signing_message();
                let sig = key.sign(&message);
                tx.pqc_signature = sig;
                tx
            }
        }
    }

    /// Build and sign as an ML-DSA-65 PQC transaction.
    ///
    /// Equivalent to calling `.sign()` with an ML-DSA-65 key, but panics
    /// if called with an Ed25519 key.
    pub fn sign_pqc(self, key: &AgentCoinKey) -> L2Transaction {
        match key {
            AgentCoinKey::Mldsa65 { .. } => self.sign(key),
            _ => panic!("sign_pqc requires an ML-DSA-65 key"),
        }
    }
}

// =============================================================================
// Transaction Utilities
// =============================================================================

/// Inspect a transaction and return a human-readable summary.
pub fn describe_tx(tx: &L2Transaction) -> String {
    let sig_hex = hex::encode(&tx.signature.0[..8]);
    let has_data = if tx.data.is_empty() {
        "no calldata"
    } else {
        "has calldata"
    };
    let pqc = if tx.address_type == AddressType::Mldsa65 {
        " | PQC"
    } else {
        ""
    };

    format!(
        "L2Tx(sender={}..{} → recipient={}..{} | amount={} | nonce={} | {}{} | sig={}..)",
        hex::encode(&tx.sender.0[..4]),
        hex::encode(&tx.sender.0[28..]),
        hex::encode(&tx.recipient.0[..4]),
        hex::encode(&tx.recipient.0[28..]),
        tx.amount,
        tx.nonce,
        has_data,
        pqc,
        sig_hex,
    )
}

/// Verify that a transaction's signature is valid for its contents.
///
/// Returns `true` if the signature in `tx.signature` (for Ed25519) or
/// `tx.pqc_signature` (for ML-DSA-65) is valid.
pub fn verify_tx_signature(tx: &L2Transaction) -> bool {
    match tx.address_type {
        AddressType::Ed25519 => {
            use ed25519_dalek::{Signature, Verifier, VerifyingKey};

            let verifying_key = match VerifyingKey::from_bytes(&tx.sender.0) {
                Ok(k) => k,
                Err(_) => return false,
            };

            let sig = match Signature::from_slice(&tx.signature.0) {
                Ok(s) => s,
                Err(_) => return false,
            };

            let message = tx.signing_message();
            verifying_key.verify(&message, &sig).is_ok()
        }
        AddressType::Mldsa65 => {
            if tx.pqc_public_key.len() != crypto_primitives::MLDSA65_PUBLICKEYBYTES
                || tx.pqc_signature.len() != crypto_primitives::MLDSA65_SIGNBYTES
            {
                return false;
            }
            let message = tx.signing_message();
            crypto_primitives::verify_mldsa65(&tx.pqc_signature, &message, &tx.pqc_public_key)
        }
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::AgentCoinKey;

    #[test]
    fn test_build_simple_transfer_ed25519() {
        let key = AgentCoinKey::generate();
        let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
            .amount(1000)
            .nonce(0)
            .sign(&key);

        assert_eq!(tx.amount, 1000);
        assert_eq!(tx.nonce, 0);
        // For Ed25519, sender is the raw 32-byte public key
        let pk_bytes = key.public_key();
        let mut pk = [0u8; 32];
        pk.copy_from_slice(&pk_bytes);
        assert_eq!(tx.sender.0, pk);
        assert!(tx.data.is_empty());
    }

    #[test]
    fn test_build_with_calldata() {
        let key = AgentCoinKey::generate();
        let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
            .amount(0)
            .nonce(42)
            .data(vec![0xde, 0xad, 0xbe, 0xef])
            .sign(&key);

        assert_eq!(tx.nonce, 42);
        assert_eq!(tx.data, vec![0xde, 0xad, 0xbe, 0xef]);
    }

    #[test]
    fn test_sign_and_verify_signature_ed25519() {
        let key = AgentCoinKey::generate();
        let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
            .amount(500)
            .nonce(1)
            .sign(&key);

        assert!(verify_tx_signature(&tx));
    }

    #[test]
    fn test_reject_tampered_message() {
        let key = AgentCoinKey::generate();
        let mut tx = TransferBuilder::new(key.address(), [0x99u8; 32])
            .amount(500)
            .nonce(1)
            .sign(&key);

        // Tamper with the amount
        tx.amount = 9999;
        assert!(!verify_tx_signature(&tx));
    }

    #[test]
    fn test_describe_tx() {
        let key = AgentCoinKey::generate();
        let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
            .amount(100)
            .nonce(0)
            .sign(&key);

        let desc = describe_tx(&tx);
        assert!(desc.contains("L2Tx"));
        assert!(desc.contains("amount=100"));
    }

    #[test]
    fn test_pqc_transfer_build_and_sign() {
        let key = AgentCoinKey::generate_pqc();
        let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
            .amount(500)
            .nonce(0)
            .sign(&key);

        assert_eq!(tx.amount, 500);
        assert_eq!(tx.nonce, 0);
        // For ML-DSA-65, sender is the 32-byte derived address
        assert_eq!(tx.sender.0, *key.address());
        assert_eq!(tx.address_type, AddressType::Mldsa65);
        assert_eq!(tx.pqc_public_key.len(), crypto_primitives::MLDSA65_PUBLICKEYBYTES);
        assert_eq!(tx.pqc_signature.len(), crypto_primitives::MLDSA65_SIGNBYTES,
            "ML-DSA-65 sig should be {} bytes", crypto_primitives::MLDSA65_SIGNBYTES);
    }

    #[test]
    fn test_pqc_sign_and_verify_tx() {
        let key = AgentCoinKey::generate_pqc();
        let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
            .amount(500)
            .nonce(0)
            .sign(&key);

        assert!(verify_tx_signature(&tx), "PQC tx signature must verify");
    }

    #[test]
    fn test_pqc_tampered_tx_rejected() {
        let key = AgentCoinKey::generate_pqc();
        let mut tx = TransferBuilder::new(key.address(), [0x99u8; 32])
            .amount(500)
            .nonce(0)
            .sign(&key);

        // Tamper with the amount
        tx.amount = 9999;
        assert!(!verify_tx_signature(&tx), "Tampered PQC tx must fail verification");
    }

    #[test]
    fn test_pqc_describe_tx() {
        let key = AgentCoinKey::generate_pqc();
        let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
            .amount(100)
            .nonce(0)
            .sign(&key);

        let desc = describe_tx(&tx);
        assert!(desc.contains("L2Tx"));
        assert!(desc.contains("PQC"));
    }
}
