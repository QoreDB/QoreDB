// SPDX-License-Identifier: Apache-2.0

const running = new Map<string, number>();

/** Marks work that a disconnection would interrupt. Call the result once it ends. */
export function beginSessionWork(sessionId: string): () => void {
  running.set(sessionId, (running.get(sessionId) ?? 0) + 1);
  let ended = false;
  return () => {
    if (ended) return;
    ended = true;
    const left = (running.get(sessionId) ?? 1) - 1;
    if (left > 0) running.set(sessionId, left);
    else running.delete(sessionId);
  };
}

export function isSessionWorking(sessionId: string): boolean {
  return running.has(sessionId);
}

export async function whileWorking<T>(sessionId: string, work: () => Promise<T>): Promise<T> {
  const endWork = beginSessionWork(sessionId);
  try {
    return await work();
  } finally {
    endWork();
  }
}
