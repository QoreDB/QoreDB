// SPDX-License-Identifier: Apache-2.0

import {
  Database,
  Download,
  Eraser,
  Eye,
  EyeOff,
  FileCode,
  Plus,
  RefreshCw,
  Sparkles,
  Star,
  Trash2,
  Upload,
  Wrench,
} from 'lucide-react';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';

import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from '@/components/ui/context-menu';

interface DatabaseContextMenuProps {
  onOpen: () => void;
  onRefresh: () => void;
  onCreateTable?: () => void;
  onDelete?: () => void;
  onExportSchema?: () => void;
  onBackup?: () => void;
  onRestore?: () => void;
  onImportSql?: () => void;
  onTruncateAll?: () => void;
  onAiSummarize?: () => void;
  canCreateTable: boolean;
  canDelete: boolean;
  canExportSchema: boolean;
  canBackup: boolean;
  canImportSql: boolean;
  canTruncateAll: boolean;
  isDocument?: boolean;
  isFavorite?: boolean;
  isHidden?: boolean;
  onToggleFavorite?: () => void;
  onToggleHidden?: () => void;
  children: ReactNode;
}

export function DatabaseContextMenu({
  onOpen,
  onRefresh,
  onCreateTable,
  onDelete,
  onExportSchema,
  onBackup,
  onRestore,
  onImportSql,
  onTruncateAll,
  onAiSummarize,
  canCreateTable,
  canDelete,
  canExportSchema,
  canBackup,
  canImportSql,
  canTruncateAll,
  isDocument,
  isFavorite,
  isHidden,
  onToggleFavorite,
  onToggleHidden,
  children,
}: DatabaseContextMenuProps) {
  const { t } = useTranslation();

  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>{children}</ContextMenuTrigger>
      <ContextMenuContent className="min-w-52">
        <ContextMenuItem onSelect={onOpen}>
          <Database size={14} />
          {t('dbtree.open')}
        </ContextMenuItem>
        <ContextMenuItem onSelect={onRefresh}>
          <RefreshCw size={14} />
          {t('dbtree.refresh')}
        </ContextMenuItem>
        {onAiSummarize && (
          <ContextMenuItem onSelect={onAiSummarize}>
            <Sparkles size={14} />
            {t('ai.explain.summarizeSchema')}
          </ContextMenuItem>
        )}
        {(onToggleFavorite || onToggleHidden) && <ContextMenuSeparator />}
        {onToggleFavorite && (
          <ContextMenuItem onSelect={onToggleFavorite}>
            <Star size={14} className={isFavorite ? 'fill-current' : undefined} />
            {t(isFavorite ? 'dbtree.unsetFavorite' : 'dbtree.setFavorite')}
          </ContextMenuItem>
        )}
        {onToggleHidden && (
          <ContextMenuItem onSelect={onToggleHidden}>
            {isHidden ? <Eye size={14} /> : <EyeOff size={14} />}
            {t(isHidden ? 'dbtree.unhide' : 'dbtree.hide')}
          </ContextMenuItem>
        )}
        {canBackup && onBackup ? (
          <>
            <ContextMenuSeparator />
            <ContextMenuSub>
              <ContextMenuSubTrigger>
                <Wrench size={14} />
                {t('dbtree.tools')}
              </ContextMenuSubTrigger>
              <ContextMenuSubContent className="min-w-52">
                {canExportSchema && onExportSchema && (
                  <ContextMenuItem onSelect={onExportSchema}>
                    <Download size={14} />
                    {t('schemaExport.menuItem')}
                  </ContextMenuItem>
                )}
                <ContextMenuItem onSelect={onBackup}>
                  <Download size={14} />
                  {t('connection.menu.backup')}
                </ContextMenuItem>
                {onRestore && (
                  <ContextMenuItem onSelect={onRestore}>
                    <Upload size={14} />
                    {t('connection.menu.restore')}
                  </ContextMenuItem>
                )}
                {canImportSql && onImportSql && (
                  <ContextMenuItem onSelect={onImportSql}>
                    <FileCode size={14} />
                    {t('importSql.menuItem')}
                  </ContextMenuItem>
                )}
              </ContextMenuSubContent>
            </ContextMenuSub>
          </>
        ) : (
          canExportSchema &&
          onExportSchema && (
            <>
              <ContextMenuSeparator />
              <ContextMenuItem onSelect={onExportSchema}>
                <Download size={14} />
                {t('schemaExport.menuItem')}
              </ContextMenuItem>
            </>
          )
        )}
        {canCreateTable && onCreateTable && (
          <>
            <ContextMenuSeparator />
            <ContextMenuItem onSelect={onCreateTable}>
              <Plus size={14} />
              {t('createTable.title')}
            </ContextMenuItem>
          </>
        )}
        {((canTruncateAll && onTruncateAll) || (canDelete && onDelete)) && <ContextMenuSeparator />}
        {canTruncateAll && onTruncateAll && (
          <ContextMenuItem
            onSelect={onTruncateAll}
            className="text-destructive focus:text-destructive focus:bg-destructive/10"
          >
            <Eraser size={14} />
            {t(isDocument ? 'truncateAll.menuItemDocument' : 'truncateAll.menuItem')}
          </ContextMenuItem>
        )}
        {canDelete && onDelete && (
          <ContextMenuItem
            onSelect={onDelete}
            className="text-destructive focus:text-destructive focus:bg-destructive/10"
          >
            <Trash2 size={14} />
            {t('dropDatabase.menuItem')}
          </ContextMenuItem>
        )}
      </ContextMenuContent>
    </ContextMenu>
  );
}
