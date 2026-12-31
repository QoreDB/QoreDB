// SPDX-License-Identifier: Apache-2.0

import { Check, Link2, Loader2, X } from 'lucide-react';
import { type FormEvent, useCallback, useEffect, useId, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { ProductionConfirmDialog } from '@/components/Guard/ProductionConfirmDialog';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { DocumentationLink } from '@/components/ui/documentation-link';
import { ScrollArea } from '@/components/ui/scroll-area';
import { Switch } from '@/components/ui/switch';
import { supportsConnectionUrl } from '@/lib/connection/connectionUrls';
import { DRIVER_ICONS, DRIVER_LABELS } from '@/lib/connection/drivers';
import { emitUiEvent, UI_EVENT_CONNECTIONS_CHANGED } from '@/lib/events/uiEvents';
import { getDriverDocsPath } from '@/lib/externalLinks';
import { EMPTY_MASKING, normalizeMasking, removesMasking } from '@/lib/masking';
import { captureWorkspaceScope, useWorkspaceStore } from '@/lib/stores/workspaceStore';
import {
  connectSavedConnection,
  disconnect,
  type SavedConnection,
  saveConnection,
  testConnection,
} from '@/lib/tauri';
import { cn } from '@/lib/utils';
import { AdvancedSection } from './connection-modal/AdvancedSection';
import { BasicSection } from './connection-modal/BasicSection';
import { ConnectionTemplatePicker } from './connection-modal/ConnectionTemplatePicker';
import { DriverPicker } from './connection-modal/DriverPicker';
import { MaskingSection } from './connection-modal/MaskingSection';
import {
  buildConnectionConfig,
  buildSaveConnectionInput,
  buildSavedConnection,
  getMissingRequirements,
} from './connection-modal/mappers';
import { UrlInput } from './connection-modal/UrlSection';
import { useConnectionForm } from './connection-modal/useConnectionForm';

interface ConnectionModalProps {
  isOpen: boolean;
  onClose: () => void;
  onConnected: (sessionId: string, connection: SavedConnection) => void;
  editConnection?: SavedConnection;
  editPassword?: string;
  onSaved?: (connection: SavedConnection) => void;
}

export function ConnectionModal({
  isOpen,
  onClose,
  onConnected,
  editConnection,
  editPassword,
  onSaved,
}: ConnectionModalProps) {
  const { t } = useTranslation();
  const projectId = useWorkspaceStore(state => state.projectId);
  const [origin, setOrigin] = useState(projectId);
  const lifecycle = useRef(0);
  useEffect(() => {
    if (!isOpen) setOrigin(projectId);
    else if (origin !== projectId) onClose();
  }, [isOpen, origin, projectId, onClose]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Closing or switching projects invalidates pending operations.
  useEffect(
    () => () => {
      lifecycle.current += 1;
    },
    [isOpen, projectId]
  );
  function captureOperation() {
    const generation = lifecycle.current;
    const inWorkspace = captureWorkspaceScope(projectId);
    return () =>
      isOpen && origin === projectId && generation === lifecycle.current && inWorkspace();
  }
  const {
    formData,
    handleChange: setField,
    handleDriverChange,
    applyParsedConfig,
    isValid,
  } = useConnectionForm({ isOpen, editConnection, editPassword });
  // One form saves one connection, however many attempts it takes to connect.
  const newId = useRef('');
  const [testing, setTesting] = useState(false);
  const [connecting, setConnecting] = useState(false);
  const [testResult, setTestResult] = useState<'success' | 'error' | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [urlParsed, setUrlParsed] = useState(false);
  const [maskingConfirmOpen, setMaskingConfirmOpen] = useState(false);
  const useUrlLabelId = useId();

  const [step, setStep] = useState<'driver' | 'form'>('driver');

  const isEditMode = !!editConnection;

  useEffect(() => {
    if (isOpen) {
      newId.current = `conn_${Date.now()}`;
      setStep(isEditMode ? 'form' : 'driver');
      setTesting(false);
      setConnecting(false);
      setTestResult(null);
      setError(null);
      setUrlParsed(false);
    }
  }, [isOpen, isEditMode]);

  const hideConnectionFields = formData.useUrl && urlParsed;
  const missingRequirements = getMissingRequirements(formData);

  function handleDriverSelect(nextDriver: Parameters<typeof handleDriverChange>[0]) {
    handleDriverChange(nextDriver);
    setUrlParsed(false);
    setTestResult(null);
    setError(null);
    setStep('form');
  }

  function handleBackToDriver() {
    setStep('driver');
    setTestResult(null);
    setError(null);
  }

  function handleChange(
    field: Parameters<typeof setField>[0],
    value: Parameters<typeof setField>[1]
  ) {
    setField(field, value);
    setTestResult(null);
    setError(null);
    // Reset URL
    if (field === 'useUrl' && !value) {
      setUrlParsed(false);
    }
  }

  const handleParseStatusChange = useCallback((isParsed: boolean) => {
    setUrlParsed(isParsed);
  }, []);

  function handleSubmit(e: FormEvent) {
    e.preventDefault();
    if (!isValid || connecting || testing) return;
    if (isEditMode) {
      const touchesProduction =
        editConnection?.environment === 'production' || formData.environment === 'production';
      if (
        touchesProduction &&
        removesMasking(editConnection?.masking ?? EMPTY_MASKING, normalizeMasking(formData.masking))
      ) {
        setMaskingConfirmOpen(true);
        return;
      }
      handleSaveOnly();
    } else {
      handleSaveAndConnect();
    }
  }

  async function handleTestConnection() {
    setTesting(true);
    setTestResult(null);
    setError(null);

    try {
      const config = buildConnectionConfig(formData);

      const result = await testConnection(config);

      if (result.success) {
        setTestResult('success');
      } else {
        setTestResult('error');
        setError(result.error || t('connection.testFail'));
      }
    } catch (err) {
      setTestResult('error');
      const errorMsg = err instanceof Error ? err.message : t('common.error');
      setError(errorMsg);
    } finally {
      setTesting(false);
    }
  }

  async function handleSaveAndConnect() {
    const isCurrent = captureOperation();
    if (!isCurrent()) return;
    setConnecting(true);
    setError(null);

    try {
      const connectionId = editConnection?.id || newId.current;
      const savedConnection = buildSavedConnection(formData, connectionId, projectId);
      // Vault and keyring failures come back as `{success:false}`, not a throw.
      const saveResult = await saveConnection(
        buildSaveConnectionInput(formData, connectionId, projectId)
      );

      if (!isCurrent()) return;
      if (!saveResult.success) {
        setError(saveResult.error || t('connection.saveFail'));
        toast.error(t('connection.saveFail'), { description: saveResult.error });
        return;
      }

      emitUiEvent(UI_EVENT_CONNECTIONS_CHANGED);

      if (isEditMode) {
        toast.success(t('connection.updateSuccess'));
        onSaved?.(savedConnection);
        requestClose();
      } else {
        const connectResult = await connectSavedConnection(projectId, connectionId);

        if (!isCurrent()) {
          if (connectResult.session_id) {
            await disconnect(connectResult.session_id).catch(() => {
              console.warn('Failed to close a connection opened after its form became inactive.');
            });
          }
          return;
        }
        if (connectResult.success && connectResult.session_id) {
          toast.success(t('connection.connectedSuccess'));
          onConnected(connectResult.session_id, savedConnection);
          requestClose();
        } else {
          setError(connectResult.error || t('connection.connectFail'));
          toast.error(t('connection.connectFail'), {
            description: connectResult.error,
          });
        }
      }
    } catch (err) {
      if (!isCurrent()) return;
      const errorMsg = err instanceof Error ? err.message : t('common.error');
      setError(errorMsg);
      toast.error(t('common.error'), { description: errorMsg });
    } finally {
      if (isCurrent()) setConnecting(false);
    }
  }

  async function handleSaveOnly() {
    const isCurrent = captureOperation();
    if (!isCurrent()) return;
    setConnecting(true);
    setError(null);

    try {
      const connectionId = editConnection?.id || newId.current;
      const savedConnection = buildSavedConnection(formData, connectionId, projectId);
      const saveResult = await saveConnection(
        buildSaveConnectionInput(formData, connectionId, projectId)
      );

      if (!isCurrent()) return;
      if (!saveResult.success) {
        setError(saveResult.error || t('connection.saveFail'));
        toast.error(t('connection.saveFail'), { description: saveResult.error });
        return;
      }

      emitUiEvent(UI_EVENT_CONNECTIONS_CHANGED);
      toast.success(isEditMode ? t('connection.updateSuccess') : t('connection.saveSuccess'));
      onSaved?.(savedConnection);
      requestClose();
    } catch (err) {
      if (!isCurrent()) return;
      const errorMsg = err instanceof Error ? err.message : t('common.error');
      setError(errorMsg);
      toast.error(t('common.error'), { description: errorMsg });
    } finally {
      if (isCurrent()) setConnecting(false);
    }
  }

  function requestClose() {
    onClose();
  }

  function handleOpenChange(open: boolean) {
    if (!open) {
      requestClose();
    }
  }

  return (
    <>
      <Dialog open={isOpen} onOpenChange={handleOpenChange}>
        <DialogContent
          disableExitAnimation
          className={cn('max-w-xl duration-200', step === 'driver' ? 'max-w-3xl' : 'max-w-xl')}
        >
          <DialogHeader>
            <DialogTitle>
              {isEditMode
                ? t('connection.modalTitleEdit')
                : step === 'driver'
                  ? t('connection.selectDriver')
                  : t('connection.configureConnection')}
            </DialogTitle>
          </DialogHeader>

          {step === 'driver' ? (
            <div className="py-6">
              <DriverPicker
                driver={formData.driver}
                isEditMode={isEditMode}
                onChange={handleDriverSelect}
              />
              <div className="mt-6 flex justify-end">
                <Button variant="outline" onClick={requestClose}>
                  {t('connection.cancel')}
                </Button>
              </div>
            </div>
          ) : (
            <form onSubmit={handleSubmit} className="contents">
              <ScrollArea className="max-h-[75vh]" hideScrollbar>
                <div className="grid gap-4 py-4">
                  {/* Driver Header with URL toggle */}
                  <div className="flex items-center justify-between p-3 rounded-md bg-muted/30 border border-border">
                    <div className="flex items-center gap-3">
                      <div className="w-8 h-8 rounded p-1 bg-background border border-border flex items-center justify-center">
                        <img
                          src={`/databases/sm/${DRIVER_ICONS[formData.driver]}`}
                          alt={DRIVER_LABELS[formData.driver]}
                          className="w-full h-full object-contain"
                        />
                      </div>
                      <span className="text-sm font-semibold">
                        {DRIVER_LABELS[formData.driver]}
                      </span>
                    </div>

                    <div className="flex items-center gap-3">
                      <DocumentationLink path={getDriverDocsPath(formData.driver)} />
                      {/* URL Mode Toggle */}
                      {!isEditMode && supportsConnectionUrl(formData.driver) && (
                        <div className="flex items-center gap-2">
                          <Link2
                            size={14}
                            className={cn(
                              'transition-colors',
                              formData.useUrl ? 'text-primary' : 'text-muted-foreground'
                            )}
                          />
                          <span
                            id={useUrlLabelId}
                            className={cn(
                              'text-xs transition-colors',
                              formData.useUrl ? 'text-primary font-medium' : 'text-muted-foreground'
                            )}
                          >
                            URL
                          </span>
                          <Switch
                            checked={formData.useUrl}
                            onCheckedChange={checked => handleChange('useUrl', checked)}
                            aria-labelledby={useUrlLabelId}
                            className="scale-90"
                          />
                        </div>
                      )}

                      {!isEditMode && supportsConnectionUrl(formData.driver) && (
                        <div className="w-px h-6 bg-border" />
                      )}

                      {!isEditMode && (
                        <Button variant="ghost" size="sm" onClick={handleBackToDriver}>
                          {t('connection.changeDriver')}
                        </Button>
                      )}
                    </div>
                  </div>

                  {/* URL Input */}
                  {formData.useUrl && !isEditMode && supportsConnectionUrl(formData.driver) && (
                    <div className="rounded-md border border-border bg-background p-4">
                      <UrlInput
                        formData={formData}
                        onChange={handleChange}
                        onParsedConfig={applyParsedConfig}
                        onParseStatusChange={handleParseStatusChange}
                      />
                    </div>
                  )}

                  {!isEditMode && (!formData.useUrl || !supportsConnectionUrl(formData.driver)) && (
                    <ConnectionTemplatePicker driver={formData.driver} onApply={handleChange} />
                  )}

                  <BasicSection
                    formData={formData}
                    onChange={handleChange}
                    hideConnectionFields={hideConnectionFields}
                  />
                  <AdvancedSection
                    formData={formData}
                    onChange={handleChange}
                    hideUrlDerivedFields={hideConnectionFields}
                  />
                  <MaskingSection
                    masking={formData.masking}
                    onChange={next => handleChange('masking', next)}
                  />

                  {error && (
                    <div className="p-3 rounded-md bg-error/10 border border-error/20 text-error text-sm flex items-center gap-2">
                      <X size={14} />
                      {error}
                    </div>
                  )}
                  {testResult === 'success' && (
                    <div className="p-3 rounded-md bg-success/10 border border-success/20 text-success text-sm flex items-center gap-2">
                      <Check size={14} />
                      {t('connection.testSuccess')}
                    </div>
                  )}
                  {!error && missingRequirements.length > 0 && (
                    <div className="p-3 rounded-md bg-muted/40 border border-border text-muted-foreground text-xs">
                      {t('connection.missingRequired')}{' '}
                      <span className="text-foreground">
                        {missingRequirements.map(key => t(key)).join(', ')}
                      </span>
                    </div>
                  )}
                </div>
              </ScrollArea>

              <DialogFooter>
                <Button type="button" variant="outline" onClick={requestClose}>
                  {t('connection.cancel')}
                </Button>
                <Button
                  type="button"
                  variant="secondary"
                  className="transition-all"
                  onClick={handleTestConnection}
                  disabled={!isValid || testing}
                >
                  {testing && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
                  {t('connection.test')}
                </Button>
                <div title={!isValid ? t('connection.validationError') : undefined}>
                  <Button type="submit" disabled={!isValid || connecting}>
                    {connecting && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
                    {isEditMode ? t('connection.saveChanges') : t('connection.saveConnect')}
                  </Button>
                </div>
              </DialogFooter>
            </form>
          )}
        </DialogContent>
      </Dialog>
      <ProductionConfirmDialog
        open={maskingConfirmOpen}
        title={t('connection.masking.removeConfirmTitle')}
        description={t('connection.masking.removeConfirmDescription')}
        confirmationLabel={(formData.database || formData.name || 'PROD').trim() || 'PROD'}
        confirmLabel={t('connection.masking.removeConfirmLabel')}
        onConfirm={() => {
          setMaskingConfirmOpen(false);
          handleSaveOnly();
        }}
        onOpenChange={setMaskingConfirmOpen}
      />
    </>
  );
}
