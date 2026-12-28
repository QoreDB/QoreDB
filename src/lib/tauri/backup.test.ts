// SPDX-License-Identifier: Apache-2.0

import { readdirSync, readFileSync } from 'node:fs';
import type { TFunction } from 'i18next';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@/lib/transport', () => ({ invoke, isWeb: false, listen: vi.fn() }));

import { BACKUP_ERRORS, describeBackupError, startRestore } from './backup';

const t = ((key: string) => key) as unknown as TFunction;

describe('startRestore', () => {
  beforeEach(() => invoke.mockReset());

  it('acknowledges with a token bound to the connection', async () => {
    invoke.mockResolvedValueOnce({ token: 'ctok-1', expires_in_secs: 60 });
    const options = { input_path: '/a.sql', format: 'sql' as const };
    await startRestore(options, 'conn-1', 'project-1');
    expect(invoke.mock.calls).toEqual([
      [
        'request_confirmation_token',
        { action: 'acknowledge_dangerous_query', sessionId: 'conn-1' },
      ],
      [
        'start_restore',
        {
          options,
          connectionId: 'conn-1',
          projectId: 'project-1',
          acknowledgedDangerous: true,
          confirmationToken: 'ctok-1',
        },
      ],
    ]);
  });
});

describe('describeBackupError', () => {
  it('translates a refusal, with its detail', () => {
    expect(describeBackupError(t, 'backup_read_only')).toBe('backup.errors.backup_read_only');
    expect(describeBackupError(t, 'backup_tool_missing: pg_dump')).toBe(
      'backup.errors.backup_tool_missing (pg_dump)'
    );
  });

  it('returns any other message as it is', () => {
    expect(describeBackupError(t, new Error('SSH: timed out'))).toBe('SSH: timed out');
  });

  it('knows every refusal of the backend, in every language', () => {
    const backend = readFileSync('src-tauri/src/backup/mod.rs', 'utf8');
    const codes = [...backend.matchAll(/pub const \w+: &str = "(backup_\w+)";/g)].map(m => m[1]);
    expect(codes.sort()).toEqual([...BACKUP_ERRORS]);
    for (const file of readdirSync('src/locales').filter(name => name.endsWith('.json'))) {
      const { backup } = JSON.parse(readFileSync(`src/locales/${file}`, 'utf8'));
      expect(Object.keys(backup.errors).sort(), file).toEqual([...BACKUP_ERRORS]);
    }
  });
});
