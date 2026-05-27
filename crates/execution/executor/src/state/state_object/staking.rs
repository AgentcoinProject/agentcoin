use super::{RequireFields, State};
use crate::{
    internal_contract::{
        get_settled_param_vote_count, storage_point_prop,
    },
    return_if, try_loaded,
};
use cfx_parameters::consensus::ONE_UAGENTIC_IN_DRIP;
use cfx_statedb::{
    global_params::{
        AccumulateInterestRate, InterestRate, PowBaseReward, TotalStaking,
    },
    Result as DbResult,
};
use cfx_types::{Address, AddressSpaceUtil, U256};

// Staking balance

impl State {
    pub fn staking_balance(&self, address: &Address) -> DbResult<U256> {
        let acc = try_loaded!(self.read_native_account_lock(address));
        Ok(*acc.staking_balance())
    }

    pub fn withdrawable_staking_balance(
        &self, address: &Address, current_block_number: u64,
    ) -> DbResult<U256> {
        let acc = try_loaded!(self.read_account_ext_lock(
            &address.with_native_space(),
            RequireFields::VoteStakeList,
        ));
        Ok(acc.withdrawable_staking_balance(current_block_number))
    }

    pub fn locked_staking_balance_at_block_number(
        &self, address: &Address, block_number: u64,
    ) -> DbResult<U256> {
        let acc = try_loaded!(self.read_account_ext_lock(
            &address.with_native_space(),
            RequireFields::VoteStakeList,
        ));
        Ok(acc.staking_balance()
            - acc.withdrawable_staking_balance(block_number))
    }

    pub fn vote_stake_list_length(&self, address: &Address) -> DbResult<usize> {
        let acc = try_loaded!(self.read_account_ext_lock(
            &address.with_native_space(),
            RequireFields::VoteStakeList
        ));
        Ok(acc.vote_stake_list().len())
    }

    pub fn vote_lock(
        &mut self, address: &Address, amount: &U256, unlock_block_number: u64,
    ) -> DbResult<()> {
        return_if!(amount.is_zero());

        self.write_account_ext_lock(
            &address.with_native_space(),
            RequireFields::VoteStakeList,
        )?
        .vote_lock(*amount, unlock_block_number);
        Ok(())
    }

    pub fn remove_expired_vote_stake_info(
        &mut self, address: &Address, current_block_number: u64,
    ) -> DbResult<()> {
        let mut account = self.write_native_account_lock(&address)?;
        account.cache_ext_fields(false, true, &self.db)?;
        account.remove_expired_vote_stake_info(current_block_number);
        Ok(())
    }

    pub fn deposit_list_length(&self, address: &Address) -> DbResult<usize> {
        let acc = try_loaded!(self.read_account_ext_lock(
            &address.with_native_space(),
            RequireFields::DepositList
        ));
        Ok(acc.deposit_list().len())
    }

    pub fn deposit(
        &mut self, address: &Address, amount: &U256, current_block_number: u64,
        cip_97: bool,
    ) -> DbResult<()> {
        return_if!(amount.is_zero());

        let acc_interest_rate =
            self.global_stat.get::<AccumulateInterestRate>();
        self.write_account_ext_lock(
            &address.with_native_space(),
            RequireFields::DepositList,
        )?
        .deposit(
            *amount,
            acc_interest_rate,
            current_block_number,
            cip_97,
        );
        *self.global_stat.val::<TotalStaking>() += *amount;
        Ok(())
    }

    pub fn withdraw(
        &mut self, address: &Address, amount: &U256, cip_97: bool,
    ) -> DbResult<U256> {
        return_if!(amount.is_zero());

        let accumulated_interest_rate =
            self.global_stat.get::<AccumulateInterestRate>();
        let interest = self
            .write_account_ext_lock(
                &address.with_native_space(),
                RequireFields::DepositList,
            )?
            .withdraw(*amount, accumulated_interest_rate, cip_97);

        // the interest will be put in balance.
        self.add_total_issued(interest);
        *self.global_stat.val::<TotalStaking>() -= *amount;
        Ok(interest)
    }
}

impl State {
    pub fn inc_distributable_pos_interest(
        &mut self, _block_number: u64,
    ) -> DbResult<()> {
        // PoS was removed, so this is a no-op stub.
        Ok(())
    }
}

pub fn initialize_or_update_dao_voted_params(
    state: &mut State, _cip105: bool,
) -> DbResult<()> {
    let vote_count = get_settled_param_vote_count(state).expect("db error");
    debug!(
        "initialize_or_update_dao_voted_params: vote_count={:?}",
        vote_count
    );
    debug!(
        "before interest: {} base_reward:{}",
        state.global_stat.refr::<InterestRate>(),
        state.global_stat.refr::<PowBaseReward>(),
    );

    // Update interest rate from votes
    *state.global_stat.val::<InterestRate>() =
        vote_count.pos_reward_interest.compute_next_params(
            state.global_stat.get::<InterestRate>(),
            U256::zero(),
        );

    // Initialize or update PoW base reward.
    let pow_base_reward = state.global_stat.val::<PowBaseReward>();
    if !pow_base_reward.is_zero() {
        *pow_base_reward = vote_count
            .pow_base_reward
            .compute_next_params(*pow_base_reward, U256::zero());
    } else {
        *pow_base_reward =
            U256::from(cfx_parameters::consensus_internal::INITIAL_BASE_MINING_REWARD_IN_UAGENTIC)
            * U256::from(ONE_UAGENTIC_IN_DRIP);
    }

    // Only write storage_collateral_refund_ratio if it has been set in the
    // db. This keeps the state unchanged before cip107 is enabled.
    let old_storage_point_prop =
        state.get_system_storage(&storage_point_prop())?;
    if !old_storage_point_prop.is_zero() {
        debug!("old_storage_point_prop: {}", old_storage_point_prop);
        state.set_system_storage(
            storage_point_prop().to_vec(),
            vote_count.storage_point_prop.compute_next_params(
                old_storage_point_prop,
                U256::zero(),
            ),
        )?;
    }

    let old_base_fee_prop = state.get_base_price_prop();
    if !old_base_fee_prop.is_zero() {
        state.set_base_fee_prop(
            vote_count
                .base_fee_prop
                .compute_next_params(old_base_fee_prop, U256::zero()),
        )
    }
    debug!(
        "interest: {} base_reward: {}",
        state.global_stat.refr::<InterestRate>(),
        state.global_stat.refr::<PowBaseReward>()
    );

    Ok(())
}
