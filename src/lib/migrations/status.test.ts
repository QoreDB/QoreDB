// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from 'vitest';
import { acceptRefusal, nextMigrationDirection } from './status';

describe('nextMigrationDirection', () => {
  it('rolls back an applied migration', () => {
    expect(nextMigrationDirection({ status: 'applied', failed_direction: null })).toBe('down');
  });

  it('resumes the direction of a failed rollback', () => {
    expect(nextMigrationDirection({ status: 'failed', failed_direction: 'down' })).toBe('down');
  });

  it('retries up after a failed apply', () => {
    expect(nextMigrationDirection({ status: 'failed', failed_direction: 'up' })).toBe('up');
  });

  it('applies pending and rolled-back migrations', () => {
    expect(nextMigrationDirection({ status: 'pending', failed_direction: null })).toBe('up');
    expect(nextMigrationDirection({ status: 'rolled_back', failed_direction: null })).toBe('up');
  });
});

describe('acceptRefusal', () => {
  const none = { force: false, allowOutOfOrder: false };

  it('keeps the order and the drift overrides apart', () => {
    expect(acceptRefusal('out_of_order', none)).toEqual({ force: false, allowOutOfOrder: true });
    expect(acceptRefusal('checksum_mismatch', none)).toEqual({
      force: true,
      allowOutOfOrder: false,
    });
  });

  it('adds up when both refusals are accepted in turn', () => {
    const gap = acceptRefusal('out_of_order', none);
    expect(gap && acceptRefusal('partially_applied', gap)).toEqual({
      force: true,
      allowOutOfOrder: true,
    });
  });

  it('stops asking once the override did not help', () => {
    expect(acceptRefusal('out_of_order', { force: false, allowOutOfOrder: true })).toBeNull();
    expect(acceptRefusal('partially_applied', { force: true, allowOutOfOrder: false })).toBeNull();
  });
});
