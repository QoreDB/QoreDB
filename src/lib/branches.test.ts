// SPDX-License-Identifier: Apache-2.0

import type { TFunction } from 'i18next';
import { describe, expect, it } from 'vitest';
import de from '../locales/de.json';
import en from '../locales/en.json';
import es from '../locales/es.json';
import fr from '../locales/fr.json';
import ja from '../locales/ja.json';
import ko from '../locales/ko.json';
import ptBR from '../locales/pt-BR.json';
import ru from '../locales/ru.json';
import zhCN from '../locales/zh-CN.json';
import {
  BRANCH_ERRORS,
  branchErrorCode,
  chooseTreatment,
  describeBranchError,
  suggestBranchName,
  tableLabel,
} from './branches';

const t = ((key: string) => key) as unknown as TFunction;
const email = { table: { name: 'users' }, column: 'email' };

describe('branch errors', () => {
  it('has a message for every code in every language', () => {
    for (const locale of [en, fr, de, es, ptBR, ru, ja, ko, zhCN]) {
      expect(Object.keys(locale.branches.errors).sort()).toEqual([...BRANCH_ERRORS].sort());
    }
  });

  it('keeps what follows the code, and any other message', () => {
    expect(describeBranchError(t, 'branch_mask_refused: users.email: CHECK failed')).toBe(
      'branches.errors.branch_mask_refused (users.email: CHECK failed)'
    );
    expect(describeBranchError(t, new Error('branch_busy'))).toBe('branches.errors.branch_busy');
    expect(describeBranchError(t, 'Connection refused')).toBe('Connection refused');
    expect(branchErrorCode('branch_busy_bee')).toBeNull();
  });
});

describe('chooseTreatment', () => {
  const none = { lifted: [], rules: [] };
  const detected = { groupId: 'g', byDefault: 'substitute' as const, columns: [email] };

  it('lifts a detected group and masks it again', () => {
    const lifted = chooseTreatment(none, detected, 'clear');
    expect(lifted).toEqual({ lifted: ['g'], rules: [] });
    expect(chooseTreatment(lifted, detected, 'substitute')).toEqual(none);
  });

  it('replaces the rule of a column instead of piling them up', () => {
    const target = { byDefault: 'clear' as const, columns: [email] };
    const substituted = chooseTreatment(none, target, 'substitute');
    const emptied = chooseTreatment(substituted, target, 'null');
    expect(emptied.rules).toEqual([{ ...email, strategy: 'null' }]);
    expect(chooseTreatment(emptied, target, 'clear')).toEqual(none);
  });

  it('drops the rule of every column of a group', () => {
    const linked = { table: { name: 'orders' }, column: 'customer_email' };
    const choices = { lifted: [], rules: [{ ...linked, strategy: 'null' as const }] };
    const group = { ...detected, columns: [email, linked] };
    expect(chooseTreatment(choices, group, 'clear')).toEqual({ lifted: ['g'], rules: [] });
  });
});

describe('names', () => {
  it('suggests a free name, whatever its case', () => {
    expect(suggestBranchName('Shop', [])).toBe('Shop-1');
    expect(suggestBranchName('Shop', ['shop-1', 'SHOP-2'])).toBe('Shop-3');
  });

  it('leaves out the default schema', () => {
    expect(tableLabel({ schema: 'main', name: 'a' })).toBe('a');
    expect(tableLabel({ schema: 'sales', name: 'a' })).toBe('sales.a');
  });
});
