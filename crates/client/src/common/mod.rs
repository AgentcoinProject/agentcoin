// Copyright 2020 Conflux Foundation. All rights reserved.
// Conflux is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

use log::{debug, info};
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
    thread,
    time::{Duration, Instant},
};

use cfx_rpc_builder::RpcServerHandle;
use parking_lot::{Condvar, Mutex};
// rand_08 used indirectly; not importing explicitly to avoid unused import warnings
use threadpool::ThreadPool;

use blockgen::BlockGenerator;
use cfx_executor::machine::{Machine, VmFactory};
use cfx_parameters::genesis::{
    DEV_GENESIS_KEY_PAIR_2, GENESIS_ACCOUNT_ADDRESS,
};
use cfx_rpc_cfx_types::apis::ApiSet;
use cfx_storage::StorageManager;
use cfx_tasks::TaskManager;
use cfx_types::{Address, AddressUtil, Space, U256};

use cfxcore::{
    block_data_manager::BlockDataManager,
    consensus::pivot_hint::PivotHint,
    genesis_block::{self as genesis, genesis_block},
    pow::PowComputer,
    statistics::Statistics,
    sync::SyncPhaseType,
    ConsensusGraph, LightProvider, NodeType, Notifications, Stopable,
    SynchronizationGraph, SynchronizationService, TransactionPool,
    WORKER_COMPUTATION_PARALLELISM,
};
use cfxcore_accounts::AccountProvider;
use malloc_size_of::{new_malloc_size_ops, MallocSizeOf, MallocSizeOfOps};
use network::NetworkService;
use secret_store::{SecretStore, SharedSecretStore};
use tokio::runtime::Runtime as TokioRuntime;
use txgen::{DirectTransactionGenerator, TransactionGenerator};

use cfx_config::{parse_config_address_string, Configuration};

/// Pin the current thread to a specific CPU core.
/// Only functional on Linux; no-op on other platforms.
#[cfg(target_os = "linux")]
pub fn pin_current_thread_to_cpu(cpu_id: usize) {
    unsafe {
        let mut cpu_set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu_id, &mut cpu_set);
        libc::sched_setaffinity(
            0, // current thread
            std::mem::size_of::<libc::cpu_set_t>(),
            &cpu_set as *const libc::cpu_set_t,
        );
    }
}

#[cfg(not(target_os = "linux"))]
pub fn pin_current_thread_to_cpu(_cpu_id: usize) {
    // No-op on non-Linux platforms
}

use crate::{
    accounts::{account_provider, keys_path},
    keylib::{public_to_address, KeyPair},
    rpc_starter::{launch_async_rpc_servers, launch_cfx_async_rpc_servers},
};
#[cfg(all(unix, feature = "jemalloc-prof"))]
use cfx_mallocator_utils::start_pprf_server;


pub mod panic_handler;
pub mod shutdown_handler;

/// Hold all top-level components for a type of client.
/// This struct implement ClientShutdownTrait.
pub struct ClientComponents<BlockGenT, Rest> {
    pub data_manager_weak_ptr: Weak<BlockDataManager>,
    pub blockgen: Option<Arc<BlockGenT>>,

    pub other_components: Rest,
}

impl<BlockGenT, Rest: MallocSizeOf> MallocSizeOf
    for ClientComponents<BlockGenT, Rest>
{
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        if let Some(data_man) = self.data_manager_weak_ptr.upgrade() {
            data_man.size_of(ops) + self.other_components.size_of(ops)
        } else {
            // If data_man is `None`, we will be just shutting down (dropping
            // components) so we don't care about the size
            0
        }
    }
}

impl<BlockGenT: 'static + Stopable, Rest> ClientTrait
    for ClientComponents<BlockGenT, Rest>
{
    fn take_out_components_for_shutdown(
        &self,
    ) ->        (
            Weak<BlockDataManager>,
            Option<Arc<dyn Stopable>>,
        ) {
        debug!("take_out_components_for_shutdown");
        let data_manager_weak_ptr = self.data_manager_weak_ptr.clone();
        let blockgen: Option<Arc<dyn Stopable>> = match self.blockgen.clone() {
            Some(blockgen) => Some(blockgen),
            None => None,
        };

        (data_manager_weak_ptr, blockgen)
    }
}

pub trait ClientTrait {
    fn take_out_components_for_shutdown(
        &self,
    ) ->        (
            Weak<BlockDataManager>,
            Option<Arc<dyn Stopable>>,
        );
}

pub fn initialize_common_modules(
    conf: &mut Configuration, exit: Arc<(Mutex<bool>, Condvar)>,
    node_type: NodeType,
) -> Result<
    (
        Arc<Machine>,
        Arc<SecretStore>,
        HashMap<Address, U256>,
        Arc<BlockDataManager>,
        Arc<PowComputer>,
        Arc<TransactionPool>,
        Arc<ConsensusGraph>,
        Arc<SynchronizationGraph>,
        Arc<NetworkService>,
        Arc<AccountProvider>,
        Arc<Notifications>,
        Arc<TokioRuntime>,
    ),
    String,
> {
    info!("Working directory: {:?}", std::env::current_dir());

    let worker_thread_pool = Arc::new(Mutex::new(ThreadPool::with_name(
        "Tx Recover".into(),
        WORKER_COMPUTATION_PARALLELISM,
    )));

    let network_config = conf.net_config()?;
    let cache_config = conf.cache_config();

    let (db_path, db_config) = conf.db_config();
    let ledger_db = db::open_database(db_path.to_str().unwrap(), &db_config)
        .map_err(|e| format!("Failed to open database {:?}", e))?;

    let secret_store = Arc::new(SecretStore::new());
    let storage_manager = Arc::new(
        StorageManager::new(conf.storage_config(&node_type))
            .expect("Failed to initialize storage."),
    );
    {
        let storage_manager_log_weak_ptr = Arc::downgrade(&storage_manager);
        let exit_clone = exit.clone();
        thread::spawn(move || loop {
            let mut exit_lock = exit_clone.0.lock();
            if exit_clone
                .1
                .wait_for(&mut exit_lock, Duration::from_millis(5000))
                .timed_out()
            {
                let manager = storage_manager_log_weak_ptr.upgrade();
                match manager {
                    None => return,
                    Some(manager) => manager.log_usage(),
                };
            } else {
                return;
            }
        });
    }

    let genesis_accounts = if conf.is_test_or_dev_mode() {
        match (
            &conf.raw_conf.genesis_secrets,
            &conf.raw_conf.genesis_evm_secrets,
        ) {
            (Some(file), evm_file) => {
                // Load core space accounts
                let mut accounts = genesis::load_secrets_file(
                    file,
                    secret_store.as_ref(),
                    Space::Native,
                )?;

                // Load EVM space accounts if specified
                if let Some(evm_file) = evm_file {
                    let evm_accounts = genesis::load_secrets_file(
                        evm_file,
                        secret_store.as_ref(),
                        Space::Ethereum,
                    )?;
                    accounts.extend(evm_accounts);
                }
                accounts
            }
            (None, Some(evm_file)) => {
                // Only load EVM space accounts
                genesis::load_secrets_file(
                    evm_file,
                    secret_store.as_ref(),
                    Space::Ethereum,
                )?
            }
            (None, None) => genesis::default(conf.is_test_or_dev_mode()),
        }
    } else {
        match conf.raw_conf.genesis_accounts {
            Some(ref file) => genesis::load_file(file, |addr_str| {
                parse_config_address_string(
                    addr_str,
                    network_config.get_network_type(),
                )
            })?,
            None => genesis::default(conf.is_test_or_dev_mode()),
        }
    };

    let consensus_conf = conf.consensus_config();
    let vm = VmFactory::new(1024 * 32);
    let machine = Arc::new(Machine::new_with_builtin(conf.common_params(), vm));

    let pow_config = conf.pow_config();
    let genesis_block = genesis_block(
        &storage_manager,
        genesis_accounts.clone(),
        GENESIS_ACCOUNT_ADDRESS,
        pow_config.initial_difficulty.into(),
        machine.clone(),
        conf.raw_conf.execute_genesis, /* need_to_execute */
        conf.raw_conf.chain_id,
    );
    storage_manager.notify_genesis_hash(genesis_block.hash());
    let mut genesis_accounts = genesis_accounts;
    let genesis_accounts = genesis_accounts
        .drain()
        .filter(|(addr, _)| addr.space == Space::Native)
        .map(|(addr, x)| (addr.address, x))
        .collect();
    debug!("Initialize genesis_block={:?}", genesis_block);

    let pow = Arc::new(PowComputer::new(pow_config.use_octopus(), pow_config.node_instance_id));

    let data_man = Arc::new(BlockDataManager::new(
        cache_config,
        Arc::new(genesis_block),
        ledger_db.clone(),
        storage_manager,
        worker_thread_pool,
        conf.data_mananger_config(),
        pow.clone(),
    ));

    let network = {
        let mut network = NetworkService::new(network_config.clone());
        network.initialize().unwrap();
        Arc::new(network)
    };

    let verification_config = conf.verification_config(machine.clone());
    let txpool = Arc::new(TransactionPool::new(
        conf.txpool_config(),
        verification_config.clone(),
        data_man.clone(),
        machine.clone(),
    ));

    let statistics = Arc::new(Statistics::new());
    let notifications = Notifications::init();
    let pivot_hint = if let Some(conf) = &consensus_conf.pivot_hint_conf {
        Some(Arc::new(PivotHint::new(conf)?))
    } else {
        None
    };

    let consensus = Arc::new(ConsensusGraph::new(
        consensus_conf,
        txpool.clone(),
        statistics.clone(),
        data_man.clone(),
        pow_config.clone(),
        pow.clone(),
        notifications.clone(),
        conf.execution_config(),
        verification_config.clone(),
        node_type,
        pivot_hint,
        conf.common_params(),
    ));

    let sync_config = conf.sync_graph_config();

    let sync_graph = Arc::new(SynchronizationGraph::new(
        consensus.clone(),
        data_man.clone(),
        statistics.clone(),
        verification_config,
        pow_config,
        pow.clone(),
        sync_config,
        notifications.clone(),
        machine.clone(),
    ));
    let refresh_time =
        Duration::from_millis(conf.raw_conf.account_provider_refresh_time_ms);

    let accounts = Arc::new(
        account_provider(
            Some(keys_path()),
            None, /* sstore_iterations */
            Some(refresh_time),
        )
        .expect("failed to initialize account provider"),
    );

    let tokio_runtime =
        Arc::new(TokioRuntime::new().map_err(|e| e.to_string())?);

    Ok((
        machine,
        secret_store,
        genesis_accounts,
        data_man,
        pow,
        txpool,
        consensus,
        sync_graph,
        network,
        accounts,
        notifications,
        tokio_runtime,
    ))
}

pub fn initialize_not_light_node_modules(
    conf: &mut Configuration, exit: Arc<(Mutex<bool>, Condvar)>,
    node_type: NodeType,
) -> Result<
    (
        Arc<BlockDataManager>,
        Arc<PowComputer>,
        Arc<TransactionPool>,
        Arc<ConsensusGraph>,
        Arc<SynchronizationService>,
        Arc<BlockGenerator>,
        Arc<TokioRuntime>,
        Option<RpcServerHandle>,
        Option<RpcServerHandle>,
        Option<RpcServerHandle>,
        TaskManager,
    ),
    String,
> {
    let (
        _machine,
        secret_store,
        genesis_accounts,
        data_man,
        pow,
        txpool,
        consensus,
        sync_graph,
        network,
        accounts,
        notifications,
        tokio_runtime,
    ) = initialize_common_modules(conf, exit.clone(), node_type)?;

    let light_provider = Arc::new(LightProvider::new(
        consensus.clone(),
        sync_graph.clone(),
        Arc::downgrade(&network),
        txpool.clone(),
        conf.raw_conf.throttling_conf.clone(),
        node_type,
    ));
    light_provider.register(network.clone()).unwrap();

    let sync = Arc::new(SynchronizationService::new(
        node_type,
        network.clone(),
        sync_graph.clone(),
        conf.protocol_config(),
        conf.state_sync_config(),
        SyncPhaseType::CatchUpRecoverBlockHeaderFromDB,
        light_provider,
        consensus.clone(),
    ));
    sync.register().unwrap();

    if let Some(print_memory_usage_period_s) =
        conf.raw_conf.print_memory_usage_period_s
    {
        let secret_store = secret_store.clone();
        let data_man = data_man.clone();
        let txpool = txpool.clone();
        let consensus = consensus.clone();
        let sync = sync.clone();
        thread::Builder::new().name("MallocSizeOf".into()).spawn(
            move || loop {
                let start = Instant::now();
                let mb = 1_000_000;
                let mut ops = new_malloc_size_ops();
                let secret_store_size = secret_store.size_of(&mut ops) / mb;
                // Note `db_manager` is not wrapped in Arc, so it will still be included
                // in `data_man_size`.
                let data_manager_db_cache_size = data_man.db_manager.size_of(&mut ops) / mb;
                let storage_manager_size = data_man.storage_manager.size_of(&mut ops) / mb;
                let data_man_size = data_man.size_of(&mut ops) / mb;
                let tx_pool_size = txpool.size_of(&mut ops) / mb;
                let consensus_graph_size = consensus.size_of(&mut ops) / mb;
                let sync_graph_size =
                    sync.get_synchronization_graph().size_of(&mut ops) / mb;
                let sync_service_size = sync.size_of(&mut ops) / mb;
                info!(
                    "Malloc Size(MB): secret_store={} data_manager_db_cache_size={} \
                    storage_manager_size={} data_man={} txpool={} consensus={} sync_graph={}\
                    sync_service={}, \
                    time elapsed={:?}",
                    secret_store_size,data_manager_db_cache_size,storage_manager_size,
                    data_man_size, tx_pool_size, consensus_graph_size, sync_graph_size,
                    sync_service_size, start.elapsed(),
                );
                thread::sleep(Duration::from_secs(
                    print_memory_usage_period_s,
                ));
            },
        ).expect("Memory usage thread start fails");
    }

    let (maybe_txgen, maybe_direct_txgen) = initialize_txgens(
        consensus.clone(),
        txpool.clone(),
        sync.clone(),
        secret_store.clone(),
        genesis_accounts,
        &conf,
        network.net_key_pair().unwrap(),
    );

    let maybe_author: Option<Address> =
        conf.raw_conf.mining_author.as_ref().map(|addr_str| {
            parse_config_address_string(addr_str, network.get_network_type())
                .unwrap_or_else(|err| {
                    panic!("Error parsing mining-author {}", err)
                })
        });
    let pow_config = conf.pow_config();
    let blockgen = Arc::new(BlockGenerator::new(
        sync_graph,
        txpool.clone(),
        sync.clone(),
        maybe_txgen.clone(),
        pow_config.clone(),
        pow.clone(),
        maybe_author.clone().unwrap_or_default(),
    ));
    if conf.is_dev_mode() {
        // If `dev_block_interval_ms` is None, blocks are generated after
        // receiving RPC `cfx_sendRawTransaction`.
        if let Some(interval_ms) = conf.raw_conf.dev_block_interval_ms {
            // Automatic block generation with fixed interval.
            let bg = blockgen.test_api();
            info!("Start auto block generation");
            thread::Builder::new()
                .name("auto_mining".into())
                .spawn(move || {
                    bg.auto_block_generation(interval_ms);
                })
                .expect("Mining thread spawn error");
        }
    } else if let Some(author) = maybe_author {
        if !author.is_genesis_valid_address() || author.is_builtin_address() {
            panic!("mining-author must be user address or contract address, otherwise you will not get mining rewards!!!");
        }
        if pow_config.enable_mining() {
            let bg = blockgen.clone();
            let core_id = if conf.raw_conf.cpu_affinity_enabled {
                conf.raw_conf.cpu_affinity_start_core
            } else {
                usize::MAX // don't pin
            };
            thread::Builder::new()
                .name("mining".into())
                .spawn(move || {
                    if core_id != usize::MAX {
                        pin_current_thread_to_cpu(core_id);
                    }
                    bg.mine();
                })
                .expect("Mining thread spawn error");
        }
    }

    info!("Using new async core space RPC implementation");

    let task_manager = TaskManager::new(tokio_runtime.handle().clone());
    let task_executor = task_manager.executor();

    let eth_rpc_server_handle =
        tokio_runtime.block_on(launch_async_rpc_servers(
            consensus.clone(),
            sync.clone(),
            txpool.clone(),
            notifications.clone(),
            task_executor.clone(),
            conf,
        ))?;

    // Start V2 async core space RPC servers.
    let cfx_rpc_server_handle =
        tokio_runtime.block_on(launch_cfx_async_rpc_servers(
            consensus.clone(),
            sync.clone(),
            txpool.clone(),
            data_man.clone(),
            network.clone(),
        notifications.clone(),
            task_executor.clone(),
            accounts.clone(),
            exit.clone(),
            blockgen.test_api(),
            maybe_txgen.clone(),
            maybe_direct_txgen.clone(),
            conf,
            conf.raw_conf.public_rpc_apis.clone(),
            false,
        ))?;

    let debug_cfx_rpc_server_handle =
        tokio_runtime.block_on(launch_cfx_async_rpc_servers(
            consensus.clone(),
            sync.clone(),
            txpool.clone(),
            data_man.clone(),
            network.clone(),
        notifications.clone(),
            task_executor.clone(),
            accounts.clone(),
            exit.clone(),
            blockgen.test_api(),
            maybe_txgen.clone(),
            maybe_direct_txgen.clone(),
            conf,
            ApiSet::All,
            true,
        ))?;

    // start pprf server, which is used to serve the pprof data for heap
    // profiling
    #[cfg(all(unix, feature = "jemalloc-prof"))]
    if let Some(pprf_addr) = conf.raw_conf.profiling_listen_addr.as_ref() {
        let pprf_addr = pprf_addr.clone();
        let _pprf_server_handle = tokio_runtime.spawn(async move {
            if let Err(e) = start_pprf_server(&pprf_addr).await {
                eprintln!("Error starting pprof server: {}", e);
            }
        });
    }

    metrics::initialize(conf.metrics_config(), task_executor.clone());

    network.start();

    Ok((
        data_man,
        pow,
        txpool,
        consensus,
        sync,
        blockgen,
        tokio_runtime,
        eth_rpc_server_handle,
        cfx_rpc_server_handle,
        debug_cfx_rpc_server_handle,
        task_manager,
    ))
}

pub fn initialize_txgens(
    consensus: Arc<ConsensusGraph>, txpool: Arc<TransactionPool>,
    sync: Arc<SynchronizationService>, secret_store: SharedSecretStore,
    genesis_accounts: HashMap<Address, U256>, conf: &Configuration,
    network_key_pair: KeyPair,
) -> (
    Option<Arc<TransactionGenerator>>,
    Option<Arc<Mutex<DirectTransactionGenerator>>>,
) {
    // This tx generator directly push simple transactions and erc20
    // transactions into blocks.
    let maybe_direct_txgen_with_contract = if conf.is_test_or_dev_mode() {
        Some(Arc::new(Mutex::new(DirectTransactionGenerator::new(
            network_key_pair,
            &public_to_address(DEV_GENESIS_KEY_PAIR_2.public(), true),
            U256::from_dec_str("10000000000000000").unwrap(),
            U256::from_dec_str("10000000000000000").unwrap(),
        ))))
    } else {
        None
    };

    // This tx generator generates transactions from preconfigured multiple
    // genesis accounts and it pushes transactions into transaction pool.
    let maybe_multi_genesis_txgen = if let Some(txgen_conf) =
        conf.tx_gen_config()
    {
        let multi_genesis_txgen = Arc::new(TransactionGenerator::new(
            consensus.clone(),
            txpool.clone(),
            sync.clone(),
            secret_store.clone(),
        ));
        if txgen_conf.generate_tx {
            let txgen_clone = multi_genesis_txgen.clone();
            let join_handle =
                thread::Builder::new()
                    .name("txgen".into())
                    .spawn(move || {
                        TransactionGenerator::generate_transactions_with_multiple_genesis_accounts(
                            txgen_clone,
                            txgen_conf,
                            genesis_accounts,
                        );
                    })
                    .expect("should succeed");
            multi_genesis_txgen.set_join_handle(join_handle);
        }
        Some(multi_genesis_txgen)
    } else {
        None
    };

    (maybe_multi_genesis_txgen, maybe_direct_txgen_with_contract)
}
