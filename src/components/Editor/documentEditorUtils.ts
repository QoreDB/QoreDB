// SPDX-License-Identifier: Apache-2.0

/** Read by the MongoDB driver, which takes the field out of the document. */
const REMOVED_FIELD = { $qoreRemoved: true };

/** Updates use $set semantics: unchanged fields must not be sent back to storage. */
export function changedDocumentFields(
  initial: Record<string, unknown>,
  edited: Record<string, unknown>
): Record<string, unknown> {
  const removed = Object.keys(initial).filter(key => key !== '_id' && !(key in edited));
  return Object.fromEntries([
    ...Object.entries(edited).filter(
      ([key, value]) => JSON.stringify(value) !== JSON.stringify(initial[key])
    ),
    ...removed.map(key => [key, REMOVED_FIELD]),
  ]);
}
