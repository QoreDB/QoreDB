// SPDX-License-Identifier: Apache-2.0

import * as React from 'react';
import { keepLineBreaks } from '@/lib/lineBreaks';

const MAX_ROWS = 8;

/** A cell copied from a spreadsheet ends with a line break that is not its own. */
function pasteCell(event: React.ClipboardEvent<HTMLTextAreaElement>) {
  const [, cell] = event.clipboardData.getData('text/plain').match(/^([^\r\n]+)\r?\n$/) ?? [];
  if (cell === undefined) return;
  event.preventDefault();
  document.execCommand('insertText', false, cell);
}

export interface TextValueInputProps
  extends Omit<React.ComponentProps<'textarea'>, 'value' | 'onChange' | 'rows' | 'wrap'> {
  value: string;
  onValueChange: (value: string) => void;
}

/**
 * Edits a value as an `<input>` does, without dropping its line breaks. Enter
 * validates, Shift+Enter starts a line.
 */
export const TextValueInput = React.forwardRef<HTMLTextAreaElement, TextValueInputProps>(
  ({ value, onValueChange, ...props }, ref) => (
    <textarea
      autoComplete="off"
      autoCorrect="off"
      autoCapitalize="off"
      spellCheck={false}
      wrap="off"
      onPaste={pasteCell}
      {...props}
      ref={ref}
      rows={Math.min(value.split(/\r\n|\r|\n/, MAX_ROWS).length, MAX_ROWS)}
      value={value}
      onChange={event => onValueChange(keepLineBreaks(event.target.value, value))}
    />
  )
);
TextValueInput.displayName = 'TextValueInput';
