// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use qore_core::DriverRegistry;
#[cfg(feature = "driver-bigquery")]
use qore_drivers::drivers::bigquery::BigQueryDriver;
#[cfg(any(feature = "driver-cassandra", feature = "driver-scylladb"))]
use qore_drivers::drivers::cassandra::CassandraDriver;
#[cfg(feature = "driver-clickhouse")]
use qore_drivers::drivers::clickhouse::ClickHouseDriver;
#[cfg(feature = "driver-cockroachdb")]
use qore_drivers::drivers::cockroachdb::CockroachDbDriver;
#[cfg(feature = "driver-documentdb")]
use qore_drivers::drivers::documentdb::DocumentDbDriver;
#[cfg(feature = "driver-duckdb")]
use qore_drivers::drivers::duckdb::DuckDbDriver;
#[cfg(feature = "driver-elasticsearch")]
use qore_drivers::drivers::elasticsearch::ElasticsearchDriver;
#[cfg(feature = "driver-mariadb")]
use qore_drivers::drivers::mariadb::MariaDbDriver;
#[cfg(feature = "driver-mongodb")]
use qore_drivers::drivers::mongodb::MongoDriver;
#[cfg(feature = "driver-motherduck")]
use qore_drivers::drivers::motherduck::MotherDuckDriver;
#[cfg(any(
    feature = "driver-doris",
    feature = "driver-mysql",
    feature = "driver-singlestore",
    feature = "driver-starrocks",
    feature = "driver-tidb"
))]
use qore_drivers::drivers::mysql::MySqlDriver;
#[cfg(feature = "driver-neon")]
use qore_drivers::drivers::neon::NeonDriver;
#[cfg(feature = "driver-opensearch")]
use qore_drivers::drivers::opensearch::OpenSearchDriver;
#[cfg(feature = "driver-planetscale")]
use qore_drivers::drivers::planetscale::PlanetScaleDriver;
#[cfg(any(feature = "driver-postgres", feature = "driver-yugabytedb"))]
use qore_drivers::drivers::postgres::PostgresDriver;
#[cfg(any(
    feature = "driver-dragonfly",
    feature = "driver-garnet",
    feature = "driver-keydb",
    feature = "driver-redis",
    feature = "driver-valkey"
))]
use qore_drivers::drivers::redis::RedisDriver;
#[cfg(feature = "driver-snowflake")]
use qore_drivers::drivers::snowflake::SnowflakeDriver;
#[cfg(feature = "driver-sqlite")]
use qore_drivers::drivers::sqlite::SqliteDriver;
#[cfg(any(
    feature = "driver-azuresql",
    feature = "driver-sqlserver",
    feature = "driver-synapse"
))]
use qore_drivers::drivers::sqlserver::SqlServerDriver;
#[cfg(feature = "driver-supabase")]
use qore_drivers::drivers::supabase::SupabaseDriver;
#[cfg(feature = "driver-timescaledb")]
use qore_drivers::drivers::timescaledb::TimescaleDbDriver;
use qore_drivers::query_manager::QueryManager;
use qore_drivers::session_manager::SessionManager;

use crate::branches::BranchStore;
use crate::cache::QueryCache;
use crate::interceptor::InterceptorPipeline;
use crate::license::LicenseManager;
use crate::policy::SafetyPolicy;
use crate::ratelimit::QueryRateLimiter;
use crate::vault::VaultLock;
use crate::vault::backend::default_provider;
use crate::virtual_relations::VirtualRelationStore;

pub struct ServiceContext {
    pub registry: Arc<DriverRegistry>,
    pub session_manager: Arc<SessionManager>,
    pub query_manager: Arc<QueryManager>,
    pub query_rate_limiter: Arc<QueryRateLimiter>,
    pub query_cache: Arc<QueryCache>,
    pub policy: SafetyPolicy,
    pub interceptor: Arc<InterceptorPipeline>,
    pub virtual_relations: Arc<VirtualRelationStore>,
    pub branches: Arc<BranchStore>,
    pub vault_lock: VaultLock,
    pub license_manager: LicenseManager,
}

impl ServiceContext {
    pub fn new() -> Self {
        #[allow(unused_mut)]
        let mut registry = DriverRegistry::new();
        #[cfg(feature = "driver-postgres")]
        registry.register(Arc::new(PostgresDriver::new()));
        #[cfg(feature = "driver-mysql")]
        registry.register(Arc::new(MySqlDriver::new()));
        #[cfg(feature = "driver-tidb")]
        registry.register(Arc::new(MySqlDriver::tidb()));
        #[cfg(feature = "driver-starrocks")]
        registry.register(Arc::new(MySqlDriver::starrocks()));
        #[cfg(feature = "driver-doris")]
        registry.register(Arc::new(MySqlDriver::doris()));
        #[cfg(feature = "driver-singlestore")]
        registry.register(Arc::new(MySqlDriver::singlestore()));
        #[cfg(feature = "driver-mongodb")]
        registry.register(Arc::new(MongoDriver::new()));
        #[cfg(feature = "driver-documentdb")]
        registry.register(Arc::new(DocumentDbDriver::new()));
        #[cfg(feature = "driver-redis")]
        registry.register(Arc::new(RedisDriver::new()));
        #[cfg(feature = "driver-valkey")]
        registry.register(Arc::new(RedisDriver::valkey()));
        #[cfg(feature = "driver-dragonfly")]
        registry.register(Arc::new(RedisDriver::dragonfly()));
        #[cfg(feature = "driver-keydb")]
        registry.register(Arc::new(RedisDriver::keydb()));
        #[cfg(feature = "driver-garnet")]
        registry.register(Arc::new(RedisDriver::garnet()));
        #[cfg(feature = "driver-sqlite")]
        registry.register(Arc::new(SqliteDriver::new()));
        #[cfg(feature = "driver-duckdb")]
        registry.register(Arc::new(DuckDbDriver::new()));
        #[cfg(feature = "driver-motherduck")]
        registry.register(Arc::new(MotherDuckDriver::new()));
        #[cfg(feature = "driver-cockroachdb")]
        registry.register(Arc::new(CockroachDbDriver::new()));
        #[cfg(feature = "driver-yugabytedb")]
        registry.register(Arc::new(PostgresDriver::yugabytedb()));
        #[cfg(feature = "driver-sqlserver")]
        registry.register(Arc::new(SqlServerDriver::new()));
        #[cfg(feature = "driver-azuresql")]
        registry.register(Arc::new(SqlServerDriver::azure_sql()));
        #[cfg(feature = "driver-synapse")]
        registry.register(Arc::new(SqlServerDriver::synapse()));
        #[cfg(feature = "driver-mariadb")]
        registry.register(Arc::new(MariaDbDriver::new()));
        #[cfg(feature = "driver-planetscale")]
        registry.register(Arc::new(PlanetScaleDriver::new()));
        #[cfg(feature = "driver-supabase")]
        registry.register(Arc::new(SupabaseDriver::new()));
        #[cfg(feature = "driver-neon")]
        registry.register(Arc::new(NeonDriver::new()));
        #[cfg(feature = "driver-timescaledb")]
        registry.register(Arc::new(TimescaleDbDriver::new()));
        #[cfg(feature = "driver-cassandra")]
        registry.register(Arc::new(CassandraDriver::new()));
        #[cfg(feature = "driver-scylladb")]
        registry.register(Arc::new(CassandraDriver::scylladb()));
        #[cfg(feature = "driver-keyspaces")]
        registry.register(Arc::new(CassandraDriver::keyspaces()));
        #[cfg(feature = "driver-snowflake")]
        registry.register(Arc::new(SnowflakeDriver::new()));
        #[cfg(feature = "driver-bigquery")]
        registry.register(Arc::new(BigQueryDriver::new()));
        #[cfg(feature = "driver-clickhouse")]
        registry.register(Arc::new(ClickHouseDriver::new()));
        #[cfg(feature = "driver-elasticsearch")]
        registry.register(Arc::new(ElasticsearchDriver::new()));
        #[cfg(feature = "driver-opensearch")]
        registry.register(Arc::new(OpenSearchDriver::new()));

        let registry = Arc::new(registry);
        let session_manager = Arc::new(SessionManager::new(Arc::clone(&registry)));
        let mut vault_lock = VaultLock::new(default_provider());
        let policy = SafetyPolicy::load();
        let query_manager = Arc::new(QueryManager::new());

        let data_dir = crate::paths::app_data_dir();
        let interceptor = Arc::new(InterceptorPipeline::new(data_dir.join("interceptor")));
        let _ = interceptor.load_config();
        let virtual_relations = Arc::new(VirtualRelationStore::new(
            data_dir.join("virtual_relations"),
        ));

        let branches = Arc::new(BranchStore::new(
            data_dir.join("branches"),
            default_provider(),
        ));

        let _ = vault_lock.auto_unlock_if_no_password();
        let license_manager = LicenseManager::new(default_provider());

        Self {
            registry,
            session_manager,
            query_manager,
            query_rate_limiter: Arc::new(QueryRateLimiter::with_defaults()),
            query_cache: Arc::new(QueryCache::new()),
            policy,
            interceptor,
            virtual_relations,
            branches,
            vault_lock,
            license_manager,
        }
    }
}

impl Default for ServiceContext {
    fn default() -> Self {
        Self::new()
    }
}
