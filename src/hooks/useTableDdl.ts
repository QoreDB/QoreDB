// SPDX-License-Identifier: Apache-2.0

import { useEffect, useState } from 'react';
import type { DdlScript } from '@/lib/ddl';
import { buildTableDdl, type TableDdlRequest } from '@/lib/tauri';

const EMPTY: DdlScript = { statements: [], warnings: [], unexpressed: [] };

/**
 * The statements for a request, which has to be memoized. `isCurrent` is false
 * while they are those of an earlier one: they must not be run.
 */
export function useTableDdl(request: TableDdlRequest | null): {
  script: DdlScript;
  isCurrent: boolean;
  error: string | null;
} {
  const [built, setBuilt] = useState<{
    request: TableDdlRequest | null;
    script: DdlScript;
    error: string | null;
  }>({ request: null, script: EMPTY, error: null });

  useEffect(() => {
    if (!request) {
      setBuilt({ request, script: EMPTY, error: null });
      return;
    }
    let isStale = false;
    buildTableDdl(request)
      .then(script => {
        if (!isStale) setBuilt({ request, script, error: null });
      })
      .catch(error => {
        if (!isStale) setBuilt({ request, script: EMPTY, error: String(error) });
      });
    return () => {
      isStale = true;
    };
  }, [request]);

  return { script: built.script, isCurrent: built.request === request, error: built.error };
}
