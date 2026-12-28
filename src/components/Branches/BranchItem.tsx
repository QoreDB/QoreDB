// SPDX-License-Identifier: Apache-2.0

import {
  ChevronDown,
  ChevronRight,
  GitBranch,
  GitCompare,
  Loader2,
  LogOut,
  type LucideIcon,
  MoreVertical,
  RotateCcw,
  Terminal,
  Trash2,
} from 'lucide-react';
import { Fragment } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from '@/components/ui/context-menu';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { formatFileSize } from '@/lib/binaryUtils';
import type { Branch } from '@/lib/tauri';
import { cn } from '@/lib/utils';

interface BranchItemProps {
  branch: Branch;
  isSelected: boolean;
  isExpanded: boolean;
  isConnected: boolean;
  /** Connecting, or being reset or deleted. */
  isBusy: boolean;
  onSelect: () => void;
  onShowChanges: () => void;
  onReset: () => void;
  onDelete: () => void;
  onNewQuery?: () => void;
  onDisconnect?: () => void;
}

interface Action {
  label: string;
  icon: LucideIcon;
  run: () => void;
  isDestructive?: boolean;
}

export function BranchItem({
  branch,
  isSelected,
  isExpanded,
  isConnected,
  isBusy,
  onSelect,
  onShowChanges,
  onReset,
  onDelete,
  onNewQuery,
  onDisconnect,
}: BranchItemProps) {
  const { t, i18n } = useTranslation();
  const date = (value: string) =>
    new Date(value).toLocaleString(i18n.language, { dateStyle: 'medium', timeStyle: 'short' });
  const details = [
    t('branches.createdOn', { date: date(branch.createdAt) }),
    formatFileSize(branch.size),
    ...(branch.expiresAt ? [t('branches.expiresOn', { date: date(branch.expiresAt) })] : []),
  ].join(' · ');

  const actions: Action[][] = [
    [
      ...(isConnected && onNewQuery
        ? [{ label: t('connection.menu.newQuery'), icon: Terminal, run: onNewQuery }]
        : []),
      { label: t('branches.showChanges'), icon: GitCompare, run: onShowChanges },
      ...(isConnected && onDisconnect
        ? [{ label: t('connection.menu.disconnect'), icon: LogOut, run: onDisconnect }]
        : []),
    ],
    [
      { label: t('branches.reset'), icon: RotateCcw, run: onReset, isDestructive: true },
      { label: t('common.delete'), icon: Trash2, run: onDelete, isDestructive: true },
    ],
  ];

  return (
    <ContextMenu>
      <ContextMenuTrigger asChild disabled={isBusy}>
        <div
          title={details}
          className={cn(
            'group relative ml-4 flex min-w-0 items-center rounded-md transition-colors',
            isSelected && isConnected
              ? 'bg-(--q-accent-soft) font-medium text-(--q-accent)'
              : isSelected || isExpanded
                ? 'bg-muted text-foreground'
                : 'text-muted-foreground hover:bg-accent/10 hover:text-accent-foreground'
          )}
        >
          <button
            type="button"
            aria-expanded={isExpanded}
            disabled={isBusy}
            onClick={onSelect}
            className="flex min-w-0 flex-1 select-none items-center gap-2 rounded-md px-2 py-1 text-left text-sm text-inherit focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-(--q-accent)"
          >
            <span className="relative shrink-0">
              <GitBranch size={14} aria-hidden />
              {isConnected && !isBusy && (
                <span className="absolute -right-0.5 -bottom-0.5 h-1.5 w-1.5 rounded-full bg-success ring-1 ring-background" />
              )}
            </span>
            <span className="min-w-0 flex-1 truncate">{branch.name}</span>
            {branch.isExpired && (
              <span className="rounded-sm bg-warning/15 px-1.5 py-0.5 text-[10px] font-medium text-foreground">
                {t('branches.expired')}
              </span>
            )}
            {isBusy ? (
              <Loader2 size={14} className="mr-1 shrink-0 animate-spin" aria-hidden />
            ) : (
              <span className="flex h-6 w-6 shrink-0 items-center justify-center text-muted-foreground/50 group-focus-within:opacity-0 group-hover:opacity-0">
                {isExpanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              </span>
            )}
          </button>
          {!isBusy && (
            <div className="absolute inset-y-0 right-2 flex items-center opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 has-data-[state=open]:opacity-100">
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <Button
                    variant="ghost"
                    size="icon"
                    className="h-6 w-6"
                    aria-label={t('branches.actionsOf', { name: branch.name })}
                  >
                    <MoreVertical size={14} />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="whitespace-nowrap">
                  {actions.map((group, rank) => (
                    <Fragment key={group[0].label}>
                      {rank > 0 && <DropdownMenuSeparator />}
                      {group.map(({ label, icon: Icon, run, isDestructive }) => (
                        <DropdownMenuItem
                          key={label}
                          variant={isDestructive ? 'destructive' : 'default'}
                          onSelect={run}
                        >
                          <Icon size={14} />
                          {label}
                        </DropdownMenuItem>
                      ))}
                    </Fragment>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>
            </div>
          )}
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent className="min-w-52">
        {actions.map((group, rank) => (
          <Fragment key={group[0].label}>
            {rank > 0 && <ContextMenuSeparator />}
            {group.map(({ label, icon: Icon, run, isDestructive }) => (
              <ContextMenuItem
                key={label}
                variant={isDestructive ? 'destructive' : 'default'}
                onSelect={run}
              >
                <Icon size={14} />
                {label}
              </ContextMenuItem>
            ))}
          </Fragment>
        ))}
      </ContextMenuContent>
    </ContextMenu>
  );
}
