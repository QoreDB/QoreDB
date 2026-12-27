// SPDX-License-Identifier: BUSL-1.1

import { describe, expect, it } from 'vitest';
import type { TableSchema } from '../../lib/tauri';
import {
  buildColumnsData,
  buildInitialRowModalState,
  buildRowUpdateData,
  computePreview,
} from './rowModalUtils';

describe('row updates with masked values', () => {
  const schema = {
    columns: [
      { name: 'id', data_type: 'integer', nullable: false, is_primary_key: true },
      { name: 'email', data_type: 'text', nullable: false, is_primary_key: false },
      { name: 'salary', data_type: 'integer', nullable: true, is_primary_key: false },
      { name: 'city', data_type: 'text', nullable: true, is_primary_key: false },
    ],
    primary_key: ['id'],
    indexes: [],
    foreign_keys: [],
  } as unknown as TableSchema;
  const initialData = { id: 1, email: '••••••', salary: '••••••', city: 'Paris' };
  const maskedColumns = new Set(['email', 'salary']);

  it('sends only the changed unmasked field and agrees with the preview', () => {
    const state = buildInitialRowModalState({ schema, initialData, mode: 'update' });
    state.formData.city = 'Lyon';
    const args = { columns: schema.columns, initialData, maskedColumns, ...state };
    expect(buildRowUpdateData(args)).toEqual({ city: 'Lyon' });
    expect(
      computePreview({ ...args, schema, effectiveColumns: schema.columns, mode: 'update' })
    ).toEqual({
      type: 'update',
      changes: [{ key: 'city', previous: 'Paris', next: 'Lyon' }],
    });
  });

  it('excludes masked fields even if their form values were changed', () => {
    const state = buildInitialRowModalState({ schema, initialData, mode: 'update' });
    state.formData.email = 'replacement';
    state.formData.salary = '100';
    expect(
      buildRowUpdateData({ columns: schema.columns, initialData, maskedColumns, ...state })
    ).toEqual({});
  });

  it('never parses unchanged placeholders back into updates after masking metadata changes', () => {
    const state = buildInitialRowModalState({ schema, initialData, mode: 'update' });
    state.formData.city = 'Lyon';
    expect(buildRowUpdateData({ columns: schema.columns, initialData, ...state })).toEqual({
      city: 'Lyon',
    });
  });

  it('preserves explicit nulls and primary key changes for unmasked columns', () => {
    const state = buildInitialRowModalState({ schema, initialData, mode: 'update' });
    state.nulls.city = true;
    state.formData.id = '2';
    expect(
      buildRowUpdateData({ columns: schema.columns, initialData, maskedColumns, ...state })
    ).toEqual({ id: 2, city: null });
  });
});

describe('row values that a JavaScript number or string cannot hold', () => {
  const column = (name: string, data_type: string) => ({
    name,
    data_type,
    nullable: true,
    is_primary_key: false,
  });
  const schema = {
    columns: [
      column('big', 'bigint'),
      column('amount', 'numeric'),
      column('wait', 'interval'),
      column('doc', 'jsonb'),
      column('tags', 'ARRAY'),
    ],
    indexes: [],
    foreign_keys: [],
  } as unknown as TableSchema;
  const initialData = {
    big: { $qoreInt: '9007199254740993' },
    amount: '1234567890.12345678901',
    wait: '1 day',
    doc: { a: [1] },
    tags: ['x', null],
  };

  it('shows them as text and leaves them out while they are unchanged', () => {
    const state = buildInitialRowModalState({ schema, initialData, mode: 'update' });
    expect(state.formData).toEqual({
      big: '9007199254740993',
      amount: '1234567890.12345678901',
      wait: '1 day',
      doc: '{"a":[1]}',
      tags: '["x",null]',
    });
    expect(buildRowUpdateData({ columns: schema.columns, initialData, ...state })).toEqual({});
  });

  it('sends what was typed, neither rounded nor turned into a NULL', () => {
    const state = buildInitialRowModalState({ schema, initialData, mode: 'update' });
    Object.assign(state.formData, {
      big: '9007199254740995',
      amount: '0.12345678901234567890',
      wait: '2 days',
      doc: '{"a":[2]}',
    });
    expect(buildRowUpdateData({ columns: schema.columns, initialData, ...state })).toEqual({
      big: { $qoreInt: '9007199254740995' },
      amount: '0.12345678901234567890',
      wait: '2 days',
      doc: { a: [2] },
    });
    state.formData.amount = '12,5';
    expect(buildRowUpdateData({ columns: schema.columns, initialData, ...state }).amount).toBe(
      '12,5'
    );
  });
});

describe('columns that the database fills', () => {
  const column = (name: string, more: object) => ({
    name,
    data_type: 'integer',
    nullable: false,
    is_primary_key: false,
    ...more,
  });
  const schema = {
    columns: [
      column('id', { is_auto_increment: true, identity: 'ALWAYS' }),
      column('price', {}),
      column('total', { nullable: true, generated: { expression: 'price * 2', stored: true } }),
    ],
    indexes: [],
    foreign_keys: [],
  } as unknown as TableSchema;

  it('are left out of an insert, NULL included', () => {
    const state = buildInitialRowModalState({ schema, mode: 'insert' });
    state.formData.price = '3';
    expect(buildColumnsData({ columns: schema.columns, ...state })).toEqual({ price: 3 });
    state.formData.id = '7';
    expect(buildColumnsData({ columns: schema.columns, ...state })).toEqual({ id: 7, price: 3 });
  });
});
