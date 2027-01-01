// SPDX-License-Identifier: Apache-2.0

/**
 * A text area only reports `\n`. Gives the text back with the line breaks that
 * `previous` had, wherever the edit did not touch them.
 */
export function keepLineBreaks(edited: string, previous: string): string {
  if (!previous.includes('\r')) return edited;

  let start = 0;
  let head = 0;
  while (start < edited.length && head < previous.length) {
    const isReturn = previous[head] === '\r';
    if (edited[start] !== (isReturn ? '\n' : previous[head])) break;
    start += 1;
    head += isReturn && previous[head + 1] === '\n' ? 2 : 1;
  }

  let end = edited.length;
  let tail = previous.length;
  while (end > start && tail > head) {
    const isPair = tail - 2 >= head && previous.slice(tail - 2, tail) === '\r\n';
    const last = previous[tail - 1] === '\r' ? '\n' : previous[tail - 1];
    if (edited[end - 1] !== last) break;
    end -= 1;
    tail -= isPair ? 2 : 1;
  }

  const lineBreak = previous.match(/\r\n|\r|\n/)?.[0] ?? '\n';
  return (
    previous.slice(0, head) +
    edited.slice(start, end).replace(/\n/g, lineBreak) +
    previous.slice(tail)
  );
}
