// SPDX-License-Identifier: Apache-2.0

/** `code` is a key of `ddlWarnings` in the locales, checked by a test. */
export interface DdlWarning {
  code: string;
  params?: Record<string, string>;
}

export interface DdlScript {
  statements: string[];
  warnings: DdlWarning[];
  /** The changes that the statements do not make. */
  unexpressed: string[];
}
