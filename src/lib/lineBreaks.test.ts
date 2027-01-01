// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import { keepLineBreaks } from './lineBreaks';

describe('keepLineBreaks', () => {
  it.each([
    ['a\nb', 'a\nc', 'a\nc'],
    ['a\r\nb\r\nc', 'a\nB\nc', 'a\r\nB\r\nc'],
    ['a\r\nb', 'a\nb\nc', 'a\r\nb\r\nc'],
    ['a\r\nb\nc\rd', 'a\nb\nc\nd!', 'a\r\nb\nc\rd!'],
    ['a\r\nb\nc\rd', '!a\nb\nc\nd', '!a\r\nb\nc\rd'],
    ['a\r\n\r\nb', 'a\nb', 'a\r\nb'],
    ['a\r\nb', 'ab', 'ab'],
    ['a\r\nb', '', ''],
    ['', 'a\nb', 'a\nb'],
    ['\r', 'x', 'x'],
  ])('%j edited as %j is %j', (previous, edited, expected) => {
    expect(keepLineBreaks(edited, previous)).toBe(expected);
  });

  it('leaves a text that is not edited as it was', () => {
    for (const text of ['\r\n\n\r\r\n', 'x\r\r\ny', '\n\r']) {
      expect(keepLineBreaks(text.replace(/\r\n?/g, '\n'), text)).toBe(text);
    }
  });
});
