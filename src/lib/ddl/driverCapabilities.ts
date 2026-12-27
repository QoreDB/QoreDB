// SPDX-License-Identifier: Apache-2.0

import { Driver } from '../connection/drivers';

/** What the forms offer for a table. The backend knows how to write it. */
export interface DdlCapabilities {
  supportsForeignKeys: boolean;
  supportsCheckConstraints: boolean;
  supportsComments: boolean;
  supportsIndexes: boolean;
  supportsUniqueIndex: boolean;
  supportsIndexMethod: boolean;
  supportsPartialIndex: boolean;
}

const NO_DDL: DdlCapabilities = {
  supportsForeignKeys: false,
  supportsCheckConstraints: false,
  supportsComments: false,
  supportsIndexes: false,
  supportsUniqueIndex: false,
  supportsIndexMethod: false,
  supportsPartialIndex: false,
};

const POSTGRES_CAPS: DdlCapabilities = {
  supportsForeignKeys: true,
  supportsCheckConstraints: true,
  supportsComments: true,
  supportsIndexes: true,
  supportsUniqueIndex: true,
  supportsIndexMethod: true,
  supportsPartialIndex: true,
};

const MYSQL_CAPS: DdlCapabilities = {
  supportsForeignKeys: true,
  supportsCheckConstraints: true,
  supportsComments: true,
  supportsIndexes: true,
  supportsUniqueIndex: true,
  supportsIndexMethod: true,
  supportsPartialIndex: false,
};

const SQLITE_CAPS: DdlCapabilities = {
  supportsForeignKeys: true,
  supportsCheckConstraints: true,
  supportsComments: false,
  supportsIndexes: true,
  supportsUniqueIndex: true,
  supportsIndexMethod: false,
  supportsPartialIndex: true,
};

const DUCKDB_CAPS: DdlCapabilities = {
  supportsForeignKeys: true,
  supportsCheckConstraints: true,
  supportsComments: true,
  supportsIndexes: true,
  supportsUniqueIndex: true,
  supportsIndexMethod: false,
  supportsPartialIndex: false,
};

const CLICKHOUSE_CAPS: DdlCapabilities = {
  supportsForeignKeys: false, // ClickHouse has no FK enforcement.
  supportsCheckConstraints: true, // CONSTRAINT … CHECK is supported on MergeTree.
  supportsComments: true,
  supportsIndexes: true, // Data-skipping indices.
  supportsUniqueIndex: false,
  supportsIndexMethod: true, // INDEX … TYPE bloom_filter|minmax|set
  supportsPartialIndex: false,
};

const SQLSERVER_CAPS: DdlCapabilities = {
  supportsForeignKeys: true,
  supportsCheckConstraints: true,
  supportsComments: true,
  supportsIndexes: true,
  supportsUniqueIndex: true,
  supportsIndexMethod: false,
  supportsPartialIndex: true,
};

const SINGLESTORE_CAPS: DdlCapabilities = {
  ...MYSQL_CAPS,
  supportsForeignKeys: false,
  supportsCheckConstraints: false,
  supportsUniqueIndex: false,
};

const CAPABILITIES: Record<Driver, DdlCapabilities> = {
  [Driver.Cassandra]: NO_DDL,
  [Driver.ScyllaDb]: NO_DDL,
  [Driver.Keyspaces]: NO_DDL,
  [Driver.Snowflake]: NO_DDL,
  [Driver.BigQuery]: NO_DDL,
  [Driver.Postgres]: POSTGRES_CAPS,
  [Driver.Cockroachdb]: POSTGRES_CAPS,
  [Driver.Mysql]: MYSQL_CAPS,
  [Driver.Mariadb]: MYSQL_CAPS,
  [Driver.PlanetScale]: MYSQL_CAPS,
  [Driver.TiDb]: MYSQL_CAPS,
  [Driver.StarRocks]: NO_DDL,
  [Driver.Doris]: NO_DDL,
  [Driver.SingleStore]: SINGLESTORE_CAPS,
  [Driver.Sqlite]: SQLITE_CAPS,
  [Driver.Duckdb]: DUCKDB_CAPS,
  [Driver.Motherduck]: DUCKDB_CAPS,
  [Driver.SqlServer]: SQLSERVER_CAPS,
  [Driver.AzureSql]: SQLSERVER_CAPS,
  [Driver.Synapse]: NO_DDL,
  [Driver.Mongodb]: NO_DDL,
  [Driver.Redis]: NO_DDL,
  [Driver.Valkey]: NO_DDL,
  [Driver.Dragonfly]: NO_DDL,
  [Driver.KeyDb]: NO_DDL,
  [Driver.Garnet]: NO_DDL,
  [Driver.DocumentDb]: NO_DDL,
  [Driver.Supabase]: POSTGRES_CAPS,
  [Driver.Neon]: POSTGRES_CAPS,
  [Driver.Timescaledb]: POSTGRES_CAPS,
  [Driver.YugabyteDb]: POSTGRES_CAPS,
  [Driver.Clickhouse]: CLICKHOUSE_CAPS,
  [Driver.Elasticsearch]: NO_DDL,
  [Driver.OpenSearch]: NO_DDL,
};

export function getDdlCapabilities(driver: Driver): DdlCapabilities {
  return CAPABILITIES[driver] ?? NO_DDL;
}
