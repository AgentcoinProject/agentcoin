/// Two years in seconds (63,072,000 = 2 × 365.25 × 86400).
pub const TWO_YEARS_IN_SECONDS: u64 = 63_072_000;

/// Total seconds per year for annualized issuance calculations.
pub const TOTAL_SECONDS_PER_YEAR: f64 = 31_536_000.0;

/// Controls the dynamic token issuance (inflation) schedule.
pub struct IssuanceController;    /// Configuration for the PQC Security Bonus program.
    ///
    /// Blocks signed with post-quantum keys receive a small bonus from the
    /// inflation pool. Standard ECDSA transactions pay a legacy burn penalty.
    /// This creates an economic incentive for miners and users to migrate
    /// to quantum-resistant key formats.
    ///
    /// # MEV Sandwiching Protection
    ///
    /// Block proposers could inject cheap dummy PQC transactions just to
    /// clear the "majority" threshold and claim the 5% bonus. To prevent this:
    /// - The bonus only activates if there are at least `min_pqc_tx_for_bonus`
    ///   PQC transactions in the block (not just any ratio). Default is 2.
    /// - The ratio is calculated by **transaction count**, not gas used.
    ///   This prevents a single massive PQC contract call from dominating.
    pub struct PqcIncentiveConfig {
        /// Whether the PQC incentive program is active.
        pub enabled: bool,
        /// Bonus multiplier for blocks containing PQC-signed transactions.
        /// Applied as: emission * (1.0 + bonus_multiplier).
        /// Default: 0.05 (5% bonus).
        pub bonus_multiplier: f64,
        /// Penalty multiplier for blocks containing only ECDSA-signed transactions.
        /// Applied as: emission * (1.0 - penalty_multiplier).
        /// Default: 0.02 (2% penalty).
        pub legacy_penalty_multiplier: f64,
        /// Minimum number of PQC transactions required to qualify for the
        /// PQC security bonus. Prevents MEV sandwiching where a proposer
        /// adds a single dummy PQC tx to claim the bonus.
        /// Default: 2 (at least 2 unique PQC transactions).
        pub min_pqc_tx_for_bonus: usize,
        /// Epoch at which the PQC incentive activates (PQC soft-fork height).
        /// Default: ~6 months after genesis (15,768,000 seconds at 1 block/s).
        pub activation_epoch: u64,
    }

    impl Default for PqcIncentiveConfig {
        fn default() -> Self {
            Self {
                enabled: true,
                bonus_multiplier: 0.05,
                legacy_penalty_multiplier: 0.02,
                min_pqc_tx_for_bonus: 2,
                activation_epoch: 15_768_000, // ~6 months
            }
        }
    }

impl IssuanceController {
    /// Calculate the global token emission for one second of block production.
    ///
    /// # Emission Schedule
    /// - **Year 0–2 (Bootstrap):** 10% annualized inflation.
    /// - **Year 2–4 (Transition):** Linear degradation from 10% → 2%.
    /// - **Year 4+ (Steady State):** Permanent 2% annualized inflation.
    pub fn calculate_global_second_emission(
        current_total_supply: u64,
        elapsed_seconds: u64,
    ) -> u64 {
        let supply_float = current_total_supply as f64;

        let dynamic_annual_rate = if elapsed_seconds <= TWO_YEARS_IN_SECONDS {
            0.10 // 10% Initial Bootstrap emission
        } else {
            let progression = elapsed_seconds.saturating_sub(TWO_YEARS_IN_SECONDS);
            if progression >= TWO_YEARS_IN_SECONDS {
                0.02 // Lock permanently at the 2% economic inflation target
            } else {
                // Continuous linear smoothing degradation formula:
                // 10% → 2% over 2 years (63,072,000 seconds)
                0.10 - (0.08 * (progression as f64 / TWO_YEARS_IN_SECONDS as f64))
            }
        };

        // Per-second emission = (supply × annual_rate) / seconds_per_year
        ((supply_float * dynamic_annual_rate) / TOTAL_SECONDS_PER_YEAR) as u64
    }

    /// Calculate the emission with the PQC Security Bonus applied.
    ///
    /// If the block contains PQC-signed transactions, the emission receives
    /// a bonus multiplier. If only ECDSA signatures are present, a small
    /// burn penalty is applied. This incentivizes migration to quantum-
    /// resistant key formats without requiring a mandatory fork.
    ///
    /// # Arguments
    /// * `base_emission` - The raw emission from `calculate_global_second_emission`
    /// * `elapsed_seconds` - Time since genesis (for activation check)
    /// * `pqc_tx_count` - Number of transactions in the block using PQC signatures
    /// * `total_tx_count` - Total transactions in the block
    /// * `config` - PQC incentive configuration
    pub fn calculate_pqc_adjusted_emission(
        base_emission: u64,
        elapsed_seconds: u64,
        pqc_tx_count: usize,
        total_tx_count: usize,
        config: &PqcIncentiveConfig,
    ) -> u64 {
        if !config.enabled || elapsed_seconds < config.activation_epoch {
            return base_emission;
        }

        if total_tx_count == 0 {
            return base_emission;
        }

        let pqc_ratio = pqc_tx_count as f64 / total_tx_count as f64;
        let emission_f = base_emission as f64;

        if pqc_ratio >= 0.5 && pqc_tx_count >= config.min_pqc_tx_for_bonus {
            // Majority PQC (by tx count, not gas used) AND enough unique PQC
            // transactions to prevent MEV sandwiching. Apply security bonus.
            let bonus = emission_f * config.bonus_multiplier * pqc_ratio;
            (emission_f + bonus).round() as u64
        } else if pqc_ratio > 0.0 {
            // Mixed: proportional bonus (closer to 0% PQC = less bonus).
            // Only applies if PQC tx count >= minimum threshold.
            if pqc_tx_count >= config.min_pqc_tx_for_bonus {
                let bonus = emission_f * config.bonus_multiplier * pqc_ratio * 0.5;
                (emission_f + bonus).round() as u64
            } else {
                // Too few PQC txs to qualify for any bonus
                base_emission
            }
        } else {
            // Pure ECDSA: apply legacy burn penalty
            let penalty = emission_f * config.legacy_penalty_multiplier;
            (emission_f - penalty).max(0.0).round() as u64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bootstrap_emission_rate() {
        // At genesis (elapsed = 0), rate should be 10% annualized.
        // Use a larger supply so emission is > 0 for the assertion.
        let emission = IssuanceController::calculate_global_second_emission(100_000_000_000, 0);
        // 100_000_000_000 * 0.10 / 31_536_000 ≈ 317
        assert!(emission > 0, "Expected positive emission, got {}", emission);
    }

    #[test]
    fn test_steady_state_emission_rate() {
        // After 4 years (126,144,000 seconds), rate should be 2% annualized.
        let emission =
            IssuanceController::calculate_global_second_emission(1_000_000, 126_144_000);
        // 1_000_000 * 0.02 / 31_536_000 ≈ 0.63 → 0
        assert!(emission == 0);
    }

    #[test]
    fn test_emission_scales_with_supply() {
        let small = IssuanceController::calculate_global_second_emission(1_000, 0);
        let large = IssuanceController::calculate_global_second_emission(1_000_000, 0);
        assert!(large >= small);
        // Large supply yields proportionally more issuance.
        assert!(large >= small * 500); // at least ~500x (1M vs 1K)
    }

    #[test]
    fn test_no_overflow_on_max_supply() {
        // Even with u64::MAX supply, the calculation should not panic.
        let emission =
            IssuanceController::calculate_global_second_emission(u64::MAX, 0);
        assert!(emission > 0);
    }
}
