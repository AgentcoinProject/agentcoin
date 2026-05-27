mod module;

pub use crate::{
    RpcServerHandle,
};
pub use crate::eth::RpcServerConfig;

pub use module::{CfxRpcModule, RpcModuleSelection};

use blockgen::BlockGeneratorTestApi;
use cfx_rpc_cfx_api::{
    CfxDebugRpcServer, CfxFilterRpcServer, CfxRpcServer, DebugRpcServer,
    PubSubApiServer, TestRpcServer, TraceServer, TxPoolServer,
};
use cfx_rpc_cfx_impl::{
    CfxFilterHandler, CfxHandler, DebugHandler, PubSubHandler,
    TestHandler, TraceHandler, TxPoolHandler,
};
use cfx_rpc_cfx_types::RpcImplConfiguration;
use cfx_tasks::TaskExecutor;
use cfxcore::{
    block_data_manager::BlockDataManager,
    Notifications, SharedConsensusGraph, SharedSynchronizationService,
    SharedTransactionPool,
};
use cfxcore_accounts::AccountProvider;
use jsonrpsee::{
    Methods, RpcModule,
};
use network::NetworkService;
use parking_lot::{Condvar, Mutex};
use std::{
    collections::HashMap,
    sync::Arc,
};
use txgen::{DirectTransactionGenerator, TransactionGenerator};


/// Holds modules to be installed per transport type
#[derive(Debug, Clone, Default)]
pub struct TransportRpcModuleConfig {
    /// http module configuration
    pub(crate) http: Option<RpcModuleSelection>,
    /// ws module configuration
    pub(crate) ws: Option<RpcModuleSelection>,
}

impl TransportRpcModuleConfig {
    /// Creates a new config with only http set
    pub fn set_http(http: impl Into<RpcModuleSelection>) -> Self {
        Self::default().with_http(http)
    }

    /// Creates a new config with only ws set
    pub fn set_ws(ws: impl Into<RpcModuleSelection>) -> Self {
        Self::default().with_ws(ws)
    }

    /// Sets the [`RpcModuleSelection`] for the http transport.
    pub fn with_http(mut self, http: impl Into<RpcModuleSelection>) -> Self {
        self.http = Some(http.into());
        self
    }

    /// Sets the [`RpcModuleSelection`] for the ws transport.
    pub fn with_ws(mut self, ws: impl Into<RpcModuleSelection>) -> Self {
        self.ws = Some(ws.into());
        self
    }

    /// Returns true if no transports are configured
    pub const fn is_empty(&self) -> bool {
        self.http.is_none() && self.ws.is_none()
    }
}

/// Holds installed modules per transport type.
#[derive(Debug, Clone, Default)]
pub struct TransportRpcModules {
    /// The original config
    pub config: TransportRpcModuleConfig,
    /// rpcs module for http
    pub http: Option<RpcModule<()>>,
    /// rpcs module for ws
    pub ws: Option<RpcModule<()>>,
}

#[derive(Clone)]
pub struct RpcModuleBuilder {
    rpc_impl_config: RpcImplConfiguration,
    consensus: SharedConsensusGraph,
    sync: SharedSynchronizationService,
    tx_pool: SharedTransactionPool,
    executor: TaskExecutor,
    data_man: Arc<BlockDataManager>,
    network: Arc<NetworkService>,
    notifications: Arc<Notifications>,
    accounts: Arc<AccountProvider>,
    exit: Arc<(Mutex<bool>, Condvar)>,
    block_gen: BlockGeneratorTestApi,
    maybe_txgen: Option<Arc<TransactionGenerator>>,
    maybe_direct_txgen: Option<Arc<Mutex<DirectTransactionGenerator>>>,
}

impl RpcModuleBuilder {
    pub fn new(
        rpc_impl_config: RpcImplConfiguration, consensus: SharedConsensusGraph,
        sync: SharedSynchronizationService, tx_pool: SharedTransactionPool,
        executor: TaskExecutor, data_man: Arc<BlockDataManager>,
        network: Arc<NetworkService>,
        notifications: Arc<Notifications>, accounts: Arc<AccountProvider>,
        exit: Arc<(Mutex<bool>, Condvar)>, block_gen: BlockGeneratorTestApi,
        maybe_txgen: Option<Arc<TransactionGenerator>>,
        maybe_direct_txgen: Option<Arc<Mutex<DirectTransactionGenerator>>>,
    ) -> Self {
        Self {
            rpc_impl_config,
            consensus,
            sync,
            tx_pool,
            executor,
            data_man,
            network,
            notifications,
            accounts,
            exit,
            block_gen,
            maybe_txgen,
            maybe_direct_txgen,
        }
    }

    pub fn build(
        self, module_config: TransportRpcModuleConfig,
    ) -> TransportRpcModules {
        let mut modules = TransportRpcModules::default();

        if !module_config.is_empty() {
            let TransportRpcModuleConfig { http, ws } = module_config.clone();

            let Self {
                rpc_impl_config,
                consensus,
                sync,
                tx_pool,
                executor,
                data_man,
                network,
                notifications,
                accounts,
                exit,
                block_gen,
                maybe_txgen,
                maybe_direct_txgen,
            } = self;

            let mut registry = RpcRegistryInner::new(
                rpc_impl_config,
                consensus,
                sync,
                tx_pool,
                executor,
                data_man,
                network,
                notifications,
                accounts,
                exit,
                block_gen,
                maybe_txgen,
                maybe_direct_txgen,
            );

            modules.config = module_config;
            modules.http = registry.maybe_module(http.as_ref());
            modules.ws = registry.maybe_module(ws.as_ref());
        }

        modules
    }
}

#[derive(Clone)]
pub struct RpcRegistryInner {
    rpc_impl_config: RpcImplConfiguration,
    consensus: SharedConsensusGraph,
    sync: SharedSynchronizationService,
    tx_pool: SharedTransactionPool,
    executor: TaskExecutor,
    #[allow(dead_code)]
    data_man: Arc<BlockDataManager>,
    network: Arc<NetworkService>,
    notifications: Arc<Notifications>,
    accounts: Arc<AccountProvider>,
    exit: Arc<(Mutex<bool>, Condvar)>,
    block_gen: BlockGeneratorTestApi,
    maybe_txgen: Option<Arc<TransactionGenerator>>,
    maybe_direct_txgen: Option<Arc<Mutex<DirectTransactionGenerator>>>,
    modules: HashMap<CfxRpcModule, Methods>,
}

impl RpcRegistryInner {
    pub fn new(
        rpc_impl_config: RpcImplConfiguration, consensus: SharedConsensusGraph,
        sync: SharedSynchronizationService, tx_pool: SharedTransactionPool,
        executor: TaskExecutor, data_man: Arc<BlockDataManager>,
        network: Arc<NetworkService>,
        notifications: Arc<Notifications>, accounts: Arc<AccountProvider>,
        exit: Arc<(Mutex<bool>, Condvar)>, block_gen: BlockGeneratorTestApi,
        maybe_txgen: Option<Arc<TransactionGenerator>>,
        maybe_direct_txgen: Option<Arc<Mutex<DirectTransactionGenerator>>>,
    ) -> Self {
        Self {
            rpc_impl_config,
            consensus,
            sync,
            tx_pool,
            executor,
            data_man,
            network,
            notifications,
            accounts,
            exit,
            block_gen,
            maybe_txgen,
            maybe_direct_txgen,
            modules: Default::default(),
        }
    }

    fn maybe_module(
        &mut self, config: Option<&RpcModuleSelection>,
    ) -> Option<RpcModule<()>> {
        config.map(|config| self.module_for(config))
    }

    pub fn module_for(&mut self, config: &RpcModuleSelection) -> RpcModule<()> {
        let mut module = RpcModule::new(());
        let all_methods = self.cfx_methods(config.iter_selection());
        for methods in all_methods {
            module.merge(methods).expect("No conflicts");
        }
        module
    }

    pub fn cfx_methods(
        &mut self, namespaces: impl Iterator<Item = CfxRpcModule>,
    ) -> Vec<Methods> {
        let namespaces: Vec<_> = namespaces.collect();

        let namespace_methods = |namespace| {
            self.modules
                .entry(namespace)
                .or_insert_with(|| match namespace {
                    CfxRpcModule::Debug => {
                        let mut methods = DebugHandler::new(
                            self.tx_pool.clone(),
                            self.consensus.clone(),
                            self.sync.clone(),
                            self.network.clone(),
                            self.accounts.clone(),
                            self.exit.clone(),
                        )
                        .into_rpc();
                        methods
                            .merge(CfxDebugRpcServer::into_rpc(
                                CfxHandler::new(
                                    self.rpc_impl_config.clone(),
                                    self.consensus.clone(),
                                    self.sync.clone(),
                                    self.tx_pool.clone(),
                                    self.accounts.clone(),
                                    self.block_gen.clone(),
                                ),
                            ))
                            .expect("No conflicts");
                        methods.into()
                    }
                    CfxRpcModule::Pos => {
                        // PoS module removed
                        Methods::new()
                    }
                    CfxRpcModule::Trace => {
                        let handler = TraceHandler::new(
                            *self.network.get_network_type(),
                            self.consensus.clone(),
                        );
                        handler.into_rpc().into()
                    }
                    CfxRpcModule::Txpool => TxPoolHandler::new(
                        self.tx_pool.clone(),
                        self.consensus.clone(),
                        *self.network.get_network_type(),
                    )
                    .into_rpc()
                    .into(),
                    CfxRpcModule::PubSub => PubSubHandler::new(
                        self.notifications.clone(),
                        self.executor.clone(),
                        self.consensus.clone(),
                        *self.network.get_network_type(),
                    )
                    .into_rpc()
                    .into(),
                    CfxRpcModule::Cfx => {
                        let mut module =
                            CfxRpcServer::into_rpc(CfxHandler::new(
                                self.rpc_impl_config.clone(),
                                self.consensus.clone(),
                                self.sync.clone(),
                                self.tx_pool.clone(),
                                self.accounts.clone(),
                                self.block_gen.clone(),
                            ));
                        if self
                            .rpc_impl_config
                            .poll_lifetime_in_seconds
                            .is_some()
                        {
                            let filter_module =
                                CfxFilterHandler::new_with_task_executor(
                                    self.consensus.clone(),
                                    self.tx_pool.clone(),
                                    self.notifications.epochs_ordered.clone(),
                                    self.executor.clone(),
                                    self.rpc_impl_config
                                        .poll_lifetime_in_seconds
                                        .unwrap(),
                                    self.rpc_impl_config
                                        .get_logs_filter_max_limit,
                                    *self.network.get_network_type(),
                                )
                                .into_rpc();
                            module.merge(filter_module).expect("No conflicts");
                        }
                        module.into()
                    }
                    CfxRpcModule::Test => TestHandler::new(
                        self.exit.clone(),
                        self.consensus.clone(),
                        self.network.clone(),
                        self.tx_pool.clone(),
                        self.accounts.clone(),
                        self.block_gen.clone(),
                        self.maybe_txgen.clone(),
                        self.maybe_direct_txgen.clone(),
                        self.sync.clone(),
                    )
                    .into_rpc()
                    .into(),
                })
                .clone()
        };

        namespaces.iter().copied().map(namespace_methods).collect()
    }
}
