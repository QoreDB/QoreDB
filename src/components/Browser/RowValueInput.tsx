// SPDX-License-Identifier: Apache-2.0

import { TextValueInput, type TextValueInputProps } from '@/components/ui/text-value-input';

/** Enter submits the form, unless its button is disabled, as it does in an `<input>`. */
export function RowValueInput(props: TextValueInputProps) {
  return (
    <TextValueInput
      {...props}
      onKeyDown={event => {
        if (event.key !== 'Enter' || event.shiftKey || event.nativeEvent.isComposing) return;
        event.preventDefault();
        event.currentTarget.form?.querySelector<HTMLButtonElement>('[type="submit"]')?.click();
      }}
      className="flex min-h-9 w-full resize-none rounded-md border border-(--color-border) bg-(--color-bg-0) px-3 py-1.5 font-mono text-sm text-(--color-text-0) shadow-sm transition-colors placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-(--color-accent) disabled:cursor-not-allowed disabled:opacity-50"
    />
  );
}
