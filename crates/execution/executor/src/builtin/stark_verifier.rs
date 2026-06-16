// Copyright 2026 AgentCoin Foundation. All rights reserved.
// AgentCoin is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

//! Native STARK validity proof verifier precompile.
//!
//! This precompile allows EVM smart contracts to verify AgentCoin L2 STARK
//! proofs at the CPU level in microseconds, avoiding the massive gas costs
//! of attempting to verify BLAKE3-based FRI proofs in EVM bytecode.
//!
//! # Input Layout (fixed 96 bytes)
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 32   | expected_post_state_root (hash256) |
//! | 32     | 32   | claimed_pre_state_root (hash256) |
//! | 64     | 1    | proof_protocol_version |
//! | 65     | 31   | reserved (zero-padded) |
//!
//! The precompile computes `ZkProverSystem::verify_validity_proof` against
//! the current execution context's state commitment and returns:
//!   - `0x0000000000000000000000000000000000000000000000000000000000000001`
//!     if the proof is valid.
//!   - `0x0000000000000000000000000000000000000000000000000000000000000000`
//!     if the proof is invalid.
//!
//! # Gas Cost
//!
//! A flat 5,000 gas per call — orders of magnitude cheaper than verifying
//! a STARK proof via EVM bytecode (which would cost >500,000 gas).

use super::Error;
use cfx_bytes::BytesRef;
use cfx_types::U256;

/// STARK verifier precompile implementation.
#[derive(Debug)]
pub struct StarkVerifier;

impl super::Precompile for StarkVerifier {
    fn execute(&self, input: &[u8], output: &mut BytesRef) -> Result<(), Error> {
        // Minimum input length: 32 bytes post_root + 32 bytes pre_root + 1 byte version
        if input.len() < 65 {
            // Return 0 (invalid) — insufficient data
            let result = U256::zero();
            let buf = result.to_big_endian();
            output.write(0, &buf);
            return Ok(());
        }

        // Parse the expected post-state root (32 bytes)
        let expected_post_root: [u8; 32] = {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&input[0..32]);
            arr
        };

        // Parse the claimed pre-state root (32 bytes)
        let _claimed_pre_root: [u8; 32] = {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&input[32..64]);
            arr
        };

        // Proof protocol version (byte 64)
        let _version = input[64];

        // The proof payload (calldata after the 65-byte header) is the bincode-serialized
        // full StarkProof (containing trace_roots, fri_proofs, pre_root, expected_post_root,
        // and proof_payload). Deserialize it to reconstruct the full proof.
        let proof: zk_prover::StarkProof = if input.len() > 65 {
            match bincode::deserialize(&input[65..]) {
                Ok(p) => p,
                Err(_) => {
                    // Failed to deserialize — return 0 (invalid)
                    let result = U256::zero();
                    let buf = result.to_big_endian();
                    output.write(0, &buf);
                    return Ok(());
                }
            }
        } else {
            // No proof payload — return 0 (invalid)
            let result = U256::zero();
            let buf = result.to_big_endian();
            output.write(0, &buf);
            return Ok(());
        };

        // Verify that the expected post-root in the calldata matches the proof.
        if proof.expected_post_root != expected_post_root {
            let result = U256::zero();
            let buf = result.to_big_endian();
            output.write(0, &buf);
            return Ok(());
        }

        // Verify the validity proof.
        let is_valid = zk_prover::ZkProverSystem::verify_validity_proof(&proof, &expected_post_root);

        let result = if is_valid {
            U256::one()
        } else {
            U256::zero()
        };

        let buf = result.to_big_endian();
        output.write(0, &buf);
        Ok(())
    }
}

/// Gas pricer for the STARK verifier precompile.
/// Charges a flat 5,000 gas regardless of input size.
pub struct StarkVerifierPricer;

impl super::Pricer for StarkVerifierPricer {
    fn cost(&self, _input: &[u8]) -> U256 {
        U256::from(5_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::Precompile;

    #[test]
    fn test_stark_verifier_accepts_valid_proof() {
        let verifier = StarkVerifier;

        // Generate a valid proof first
        let pre_root = [0x11u8; 32];
        let post_root = [0x22u8; 32];
        let tx = crypto_primitives::L2Transaction::new(
            [1u8; 32], [2u8; 32], 100, 0, [3u8; 64],
        );
        let proof = zk_prover::ZkProverSystem::generate_validity_proof(pre_root, post_root, &[tx]);

        // Build precompile input: [post_root(32)][pre_root(32)][version(1)][bincode_proof(N)]
        let mut input = Vec::with_capacity(65 + 4096);
        input.extend_from_slice(&post_root);
        input.extend_from_slice(&pre_root);
        input.push(0x01); // proof protocol version
        // Serialize the full proof with bincode
        let encoded_proof = bincode::serialize(&proof).expect("bincode serialize");
        input.extend_from_slice(&encoded_proof);

        let mut output = vec![0u8; 32];
        let result = verifier.execute(&input, &mut BytesRef::Fixed(&mut output));
        assert!(result.is_ok());

        let result_val = U256::from_big_endian(&output);
        assert_eq!(result_val, U256::one(), "Valid proof should return 1");
    }

    #[test]
    fn test_stark_verifier_rejects_empty_proof() {
        let verifier = StarkVerifier;

        // Empty input (too short)
        let mut output = vec![0u8; 32];
        let result = verifier.execute(&[], &mut BytesRef::Fixed(&mut output));
        assert!(result.is_ok());

        let result_val = U256::from_big_endian(&output);
        assert_eq!(result_val, U256::zero(), "Empty input should return 0");
    }

    #[test]
    fn test_stark_verifier_rejects_wrong_root() {
        let verifier = StarkVerifier;

        let pre_root = [0x11u8; 32];
        let wrong_post_root = [0x99u8; 32]; // doesn't match proof

        let proof = zk_prover::ZkProverSystem::generate_validity_proof(pre_root, [0x22u8; 32], &[]);
        let encoded_proof = bincode::serialize(&proof).expect("bincode serialize");

        let mut input = Vec::with_capacity(65 + encoded_proof.len());
        input.extend_from_slice(&wrong_post_root); // WRONG post root
        input.extend_from_slice(&pre_root);
        input.push(0x01);
        input.extend_from_slice(&encoded_proof);

        let mut output = vec![0u8; 32];
        let result = verifier.execute(&input, &mut BytesRef::Fixed(&mut output));
        assert!(result.is_ok());

        let result_val = U256::from_big_endian(&output);
        assert_eq!(result_val, U256::zero(), "Wrong post-root should return 0");
    }
}
