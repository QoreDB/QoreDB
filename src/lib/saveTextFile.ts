// SPDX-License-Identifier: Apache-2.0

import { save } from '@tauri-apps/plugin-dialog';
import { writeTextFileAtomic } from '@/lib/tauri/fileOutput';
import { isWeb } from '@/lib/transport';

/**
 * Writes generated text to a file the user picks; false when they cancel.
 *
 * A link with `download` works in a browser only: the macOS webview ignores it
 * without any error.
 */
export async function saveTextFile(
  content: string,
  filename: string,
  mimeType = 'text/plain'
): Promise<boolean> {
  if (isWeb) {
    const url = URL.createObjectURL(new Blob([content], { type: mimeType }));
    const link = document.createElement('a');
    link.href = url;
    link.download = filename;
    document.body.appendChild(link);
    link.click();
    link.remove();
    URL.revokeObjectURL(url);
    return true;
  }
  const extension = filename.slice(filename.lastIndexOf('.') + 1);
  const path = await save({
    defaultPath: filename.replace(/[\\/:*?"<>|]/g, '_'),
    filters: [{ name: extension.toUpperCase(), extensions: [extension] }],
  });
  if (!path) return false;
  await writeTextFileAtomic(path, content);
  return true;
}
