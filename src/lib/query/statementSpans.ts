// SPDX-License-Identifier: Apache-2.0

import type { StatementSpan } from '@/lib/tauri';

/**
 * The statement of the cursor: the one it is in, or right after on the same
 * line, or else the next one.
 */
export function statementAt(
  sql: string,
  spans: StatementSpan[],
  cursor: number
): StatementSpan | undefined {
  const next = spans.findIndex(span => cursor <= span.to);
  const previous = next === -1 ? spans[spans.length - 1] : spans[next - 1];
  if (next === -1 || cursor >= spans[next].from) return spans[next] ?? previous;
  const isAfterPrevious = previous && !sql.slice(previous.to, cursor).includes('\n');
  return isAfterPrevious ? previous : spans[next];
}
