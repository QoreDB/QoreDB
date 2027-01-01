// SPDX-License-Identifier: Apache-2.0

/** What an error says. Native commands reject with a text, not with an `Error`. */
export function errorText(error: unknown, fallback: string): string {
  const text =
    error && typeof error === 'object' && 'message' in error ? error.message : (error as unknown);
  return typeof text === 'string' && text ? text : fallback;
}
