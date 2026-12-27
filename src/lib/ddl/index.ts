// SPDX-License-Identifier: Apache-2.0

export { buildCreateIndexSQL } from './createIndex';
export { type DdlCapabilities, getDdlCapabilities } from './driverCapabilities';
export { buildQualifiedTableName, quoteIdentifier } from './identifiers';
export { buildDropTableSQL, buildTruncateTableSQL } from './tableOperations';
export { COLUMN_TYPES, getColumnTypes } from './typeDefinitions';
export type {
  CheckConstraintDef,
  ColumnCategory,
  ColumnDef,
  ColumnType,
  ForeignKeyDef,
  IndexDef,
  NamespaceLike,
  ReferentialAction,
  TableDefinition,
} from './types';
export type { DdlScript, DdlWarning } from './warnings';
