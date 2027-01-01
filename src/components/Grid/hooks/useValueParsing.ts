// SPDX-License-Identifier: Apache-2.0

import { useCallback } from 'react';
import {
  exactIntText,
  exactJsonText,
  isExactInt,
  parseExactJson,
  toExactValue,
} from '@/lib/query/exactInt';
import { isExactNumericType, isIntegerType, survivesDouble } from '@/lib/query/numericPrecision';
import type { Value } from '@/lib/tauri';

export interface UseValueParsingReturn {
  getEditableValue: (value: Value) => string;
  parseInputValue: (raw: string, dataType?: string) => Value;
  valuesEqual: (a: Value, b: Value) => boolean;
}

export function parseInputValue(raw: string, dataType?: string): Value {
  const trimmed = raw.trim();
  if (trimmed.toLowerCase() === 'null') return null;

  const normalizedType = dataType?.toLowerCase() ?? '';

  if (normalizedType.includes('bool')) {
    if (trimmed.toLowerCase() === 'true') return true;
    if (trimmed.toLowerCase() === 'false') return false;
    return raw;
  }

  const numericTypes = ['int', 'decimal', 'numeric', 'float', 'double', 'real', 'serial'];
  if (numericTypes.some(type => normalizedType.includes(type))) {
    if (trimmed === '') return '';
    const numericValue = Number(trimmed);
    // JSON has no infinity: `Infinity` and `1e400` would arrive as NULL.
    if (!Number.isFinite(numericValue)) return raw;
    if (isExactNumericType(normalizedType) && !survivesDouble(trimmed)) {
      // A whole number travels in its envelope and comes back typed, so the
      // engine binds an integer. A decimal has no such envelope: it leaves as
      // text, which the column converts or refuses, but never rounds.
      return isIntegerType(normalizedType) ? toExactValue(trimmed) : trimmed;
    }
    return numericValue;
  }

  if (normalizedType.includes('json')) {
    if (trimmed === '') return '';
    try {
      return parseExactJson(trimmed) as Value;
    } catch {
      return raw;
    }
  }

  return raw;
}

/** The text an input shows for a value, which `parseInputValue` reads back. */
export function editableText(value: NonNullable<Value>): string {
  if (isExactInt(value)) return exactIntText(value);
  if (typeof value === 'object') return exactJsonText(value);
  return String(value);
}

export function useValueParsing(): UseValueParsingReturn {
  const getEditableValue = useCallback(
    (value: Value): string => (value === null ? 'NULL' : editableText(value)),
    []
  );

  const valuesEqual = useCallback((a: Value, b: Value): boolean => {
    if (a === b) return true;
    if (typeof a === 'object' && typeof b === 'object' && a && b) {
      try {
        return JSON.stringify(a) === JSON.stringify(b);
      } catch {
        return false;
      }
    }
    return false;
  }, []);

  return {
    getEditableValue,
    parseInputValue,
    valuesEqual,
  };
}
