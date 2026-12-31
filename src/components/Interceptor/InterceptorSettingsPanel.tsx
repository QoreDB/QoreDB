// SPDX-License-Identifier: Apache-2.0

// All config is stored and processed in the backend (Rust) for security.

import {
  Activity,
  ChevronDown,
  ChevronRight,
  FileText,
  Gauge,
  Plus,
  RefreshCw,
  Shield,
  Trash2,
} from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { LicenseGate } from '@/components/License/LicenseGate';
import { errorText } from '@/lib/errorText';
import {
  addSafetyRule,
  BUILTIN_SAFETY_RULE_I18N,
  type GovernanceLimits,
  getGovernanceLimits,
  getInterceptorConfig,
  getSafetyRules,
  type InterceptorConfig,
  removeSafetyRule,
  type SafetyRule,
  updateGovernanceLimits,
  updateInterceptorConfig,
  updateSafetyRule,
} from '../../lib/tauri/interceptor';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import { Label } from '../ui/label';
import { Switch } from '../ui/switch';
import { SafetyRuleEditor } from './SafetyRuleEditor';

interface SectionProps {
  title: string;
  description: string;
  icon: React.ReactNode;
  children: React.ReactNode;
  defaultOpen?: boolean;
}

function Section({ title, description, icon, children, defaultOpen = true }: SectionProps) {
  const [isOpen, setIsOpen] = useState(defaultOpen);

  return (
    <div className="border border-border rounded-lg overflow-hidden">
      <button
        type="button"
        className="w-full flex items-center gap-3 p-4 text-left hover:bg-muted/50 transition-colors"
        onClick={() => setIsOpen(!isOpen)}
      >
        <div className="p-2 rounded-lg bg-muted">{icon}</div>
        <div className="flex-1 min-w-0">
          <h3 className="font-medium text-sm">{title}</h3>
          <p className="text-xs text-muted-foreground truncate">{description}</p>
        </div>
        {isOpen ? (
          <ChevronDown className="w-4 h-4 text-muted-foreground" />
        ) : (
          <ChevronRight className="w-4 h-4 text-muted-foreground" />
        )}
      </button>
      {isOpen && <div className="p-4 pt-0 space-y-4">{children}</div>}
    </div>
  );
}

interface SettingRowProps {
  label: string;
  description?: string;
  children: React.ReactNode;
}

function SettingRow({ label, description, children }: SettingRowProps) {
  return (
    <div className="flex items-start justify-between gap-4 py-2">
      <div className="space-y-0.5 flex-1 min-w-0">
        <Label className="text-sm font-medium">{label}</Label>
        {description && <p className="text-xs text-muted-foreground">{description}</p>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

export function InterceptorSettingsPanel() {
  const { t } = useTranslation();
  const [config, setConfig] = useState<InterceptorConfig | null>(null);
  const [rules, setRules] = useState<SafetyRule[]>([]);
  const [governance, setGovernance] = useState<GovernanceLimits | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [editingRule, setEditingRule] = useState<SafetyRule | null>(null);
  const [showRuleEditor, setShowRuleEditor] = useState(false);

  const getRuleLabels = useCallback(
    (rule: SafetyRule) => {
      if (rule.builtin) {
        const keys = BUILTIN_SAFETY_RULE_I18N[rule.id];
        if (keys) {
          return {
            name: t(keys.nameKey),
            description: t(keys.descriptionKey),
          };
        }
      }

      return { name: rule.name, description: rule.description };
    },
    [t]
  );

  const loadConfig = useCallback(async () => {
    try {
      setLoading(true);
      setError(null);
      const [configData, rulesData, governanceData] = await Promise.all([
        getInterceptorConfig(),
        getSafetyRules(),
        getGovernanceLimits(),
      ]);
      setConfig(configData);
      setRules(rulesData);
      setGovernance(governanceData);
    } catch (err) {
      setError(errorText(err, 'Failed to load configuration'));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadConfig();
  }, [loadConfig]);

  const updateConfig = useCallback(
    async (updates: Partial<InterceptorConfig>) => {
      if (!config) return;
      try {
        const newConfig = { ...config, ...updates };
        const updated = await updateInterceptorConfig(newConfig);
        setConfig(updated);
      } catch (err) {
        console.error('Failed to update config:', err);
      }
    },
    [config]
  );

  const updateGovernance = useCallback(
    async (updates: Partial<GovernanceLimits>) => {
      if (!governance) return;
      try {
        const newLimits = { ...governance, ...updates };
        const updated = await updateGovernanceLimits(newLimits);
        setGovernance(updated);
      } catch (err) {
        console.error('Failed to update governance limits:', err);
      }
    },
    [governance]
  );

  const handleRuleSave = useCallback(
    async (rule: SafetyRule) => {
      try {
        if (editingRule) {
          const updated = await updateSafetyRule(rule);
          setRules(updated);
        } else {
          const updated = await addSafetyRule(rule);
          setRules(updated);
        }
        setShowRuleEditor(false);
        setEditingRule(null);
      } catch (err) {
        console.error('Failed to save rule:', err);
      }
    },
    [editingRule]
  );

  const handleRuleDelete = useCallback(async (ruleId: string) => {
    try {
      const updated = await removeSafetyRule(ruleId);
      setRules(updated);
    } catch (err) {
      console.error('Failed to delete rule:', err);
    }
  }, []);

  const handleRuleToggle = useCallback(async (rule: SafetyRule, enabled: boolean) => {
    try {
      const updated = await updateSafetyRule({ ...rule, enabled });
      setRules(updated);
    } catch (err) {
      console.error('Failed to toggle rule:', err);
    }
  }, []);

  const handleAddRule = useCallback(() => {
    setEditingRule(null);
    setShowRuleEditor(true);
  }, []);

  const handleEditRule = useCallback((rule: SafetyRule) => {
    setEditingRule(rule);
    setShowRuleEditor(true);
  }, []);

  if (loading) {
    return (
      <div className="flex items-center justify-center p-8">
        <RefreshCw className="w-5 h-5 animate-spin text-muted-foreground" />
      </div>
    );
  }

  if (error || !config) {
    return (
      <div className="p-4 text-center">
        <p className="text-destructive mb-2">{error || 'Failed to load configuration'}</p>
        <Button variant="outline" size="sm" onClick={loadConfig}>
          {t('common.retry')}
        </Button>
      </div>
    );
  }

  const builtinRules = rules.filter(r => r.builtin);
  const customRules = rules.filter(r => !r.builtin);

  return (
    <div className="space-y-4">
      <Section
        title={t('interceptor.audit.title')}
        description={t('interceptor.audit.description')}
        icon={<FileText className="w-4 h-4" />}
      >
        <SettingRow
          label={t('interceptor.audit.enabled')}
          description={t('interceptor.audit.enabledDescription')}
        >
          <Switch
            checked={config.audit_enabled}
            onCheckedChange={audit_enabled => updateConfig({ audit_enabled })}
          />
        </SettingRow>

        <SettingRow
          label={t('interceptor.audit.maxEntries')}
          description={t('interceptor.audit.maxEntriesDescription')}
        >
          <Input
            type="number"
            value={config.max_audit_entries}
            onChange={e =>
              updateConfig({ max_audit_entries: parseInt(e.target.value, 10) || 10000 })
            }
            className="w-24 h-8 text-sm"
            min={1000}
            max={100000}
            disabled={!config.audit_enabled}
          />
        </SettingRow>
      </Section>

      <LicenseGate feature="profiling">
        <Section
          title={t('interceptor.profiling.title')}
          description={t('interceptor.profiling.description')}
          icon={<Activity className="w-4 h-4" />}
        >
          <SettingRow
            label={t('interceptor.profiling.enabled')}
            description={t('interceptor.profiling.enabledDescription')}
          >
            <Switch
              checked={config.profiling_enabled}
              onCheckedChange={profiling_enabled => updateConfig({ profiling_enabled })}
            />
          </SettingRow>

          <SettingRow
            label={t('interceptor.profiling.slowQueryThreshold')}
            description={t('interceptor.profiling.slowQueryThresholdDescription')}
          >
            <div className="flex items-center gap-2">
              <Input
                type="number"
                value={config.slow_query_threshold_ms}
                onChange={e =>
                  updateConfig({ slow_query_threshold_ms: parseInt(e.target.value, 10) || 1000 })
                }
                className="w-24 h-8 text-sm"
                min={100}
                max={60000}
                step={100}
                disabled={!config.profiling_enabled}
              />
              <span className="text-sm text-muted-foreground">ms</span>
            </div>
          </SettingRow>

          <SettingRow
            label={t('interceptor.profiling.maxSlowQueries')}
            description={t('interceptor.profiling.maxSlowQueriesDescription')}
          >
            <Input
              type="number"
              value={config.max_slow_queries}
              onChange={e =>
                updateConfig({ max_slow_queries: parseInt(e.target.value, 10) || 100 })
              }
              className="w-24 h-8 text-sm"
              min={10}
              max={1000}
              disabled={!config.profiling_enabled}
            />
          </SettingRow>

          <SettingRow
            label={t('interceptor.profiling.alertErrorRate')}
            description={t('interceptor.profiling.alertErrorRateDescription')}
          >
            <div className="flex items-center gap-2">
              <Input
                type="number"
                value={config.alert_error_rate_percent ?? 0}
                onChange={e =>
                  updateConfig({
                    alert_error_rate_percent: parseInt(e.target.value, 10) || 0,
                  })
                }
                className="w-24 h-8 text-sm"
                min={0}
                max={100}
                disabled={!config.profiling_enabled}
              />
              <span className="text-sm text-muted-foreground">%</span>
            </div>
          </SettingRow>

          <SettingRow
            label={t('interceptor.profiling.alertSlowQueries')}
            description={t('interceptor.profiling.alertSlowQueriesDescription')}
          >
            <Input
              type="number"
              value={config.alert_slow_queries_count ?? 0}
              onChange={e =>
                updateConfig({ alert_slow_queries_count: parseInt(e.target.value, 10) || 0 })
              }
              className="w-24 h-8 text-sm"
              min={0}
              max={10000}
              disabled={!config.profiling_enabled}
            />
          </SettingRow>
        </Section>
      </LicenseGate>

      {governance && (
        <Section
          title={t('interceptor.governance.title')}
          description={t('interceptor.governance.description')}
          icon={<Gauge className="w-4 h-4" />}
          defaultOpen={false}
        >
          <SettingRow
            label={t('interceptor.governance.maxDuration')}
            description={t('interceptor.governance.maxDurationDescription')}
          >
            <div className="flex items-center gap-2">
              <Input
                type="number"
                value={governance.max_query_duration_ms ?? ''}
                onChange={e => {
                  const val = e.target.value ? parseInt(e.target.value, 10) : null;
                  updateGovernance({ max_query_duration_ms: val });
                }}
                placeholder={t('interceptor.governance.maxDurationPlaceholder')}
                className="w-28 h-8 text-sm"
                min={1000}
                step={1000}
              />
              <span className="text-sm text-muted-foreground">ms</span>
            </div>
          </SettingRow>

          <SettingRow
            label={t('interceptor.governance.maxRows')}
            description={t('interceptor.governance.maxRowsDescription')}
          >
            <Input
              type="number"
              value={governance.max_result_rows ?? ''}
              onChange={e => {
                const val = e.target.value ? parseInt(e.target.value, 10) : null;
                updateGovernance({ max_result_rows: val });
              }}
              placeholder={t('interceptor.governance.maxRowsPlaceholder')}
              className="w-28 h-8 text-sm"
              min={1}
              step={100}
            />
          </SettingRow>

          <SettingRow
            label={t('interceptor.governance.maxConcurrent')}
            description={t('interceptor.governance.maxConcurrentDescription')}
          >
            <Input
              type="number"
              value={governance.max_concurrent_queries ?? ''}
              onChange={e => {
                const val = e.target.value ? parseInt(e.target.value, 10) : null;
                updateGovernance({ max_concurrent_queries: val });
              }}
              placeholder={t('interceptor.governance.maxConcurrentPlaceholder')}
              className="w-28 h-8 text-sm"
              min={1}
              max={100}
            />
          </SettingRow>
        </Section>
      )}

      <Section
        title={t('interceptor.safety.title')}
        description={t('interceptor.safety.description')}
        icon={<Shield className="w-4 h-4" />}
      >
        <SettingRow
          label={t('interceptor.safety.enabled')}
          description={t('interceptor.safety.enabledDescription')}
        >
          <Switch
            checked={config.safety_enabled}
            onCheckedChange={safety_enabled => updateConfig({ safety_enabled })}
          />
        </SettingRow>

        <div className="pt-4 border-t border-border">
          <Label className="text-sm font-medium mb-3 block">
            {t('interceptor.safety.builtinRules')}
          </Label>
          <div className="space-y-2">
            {builtinRules.map(rule => (
              <div
                key={rule.id}
                className="flex items-center justify-between p-3 rounded-lg border border-border bg-muted/30"
              >
                <div className="flex items-center gap-3 flex-1 min-w-0">
                  <Switch
                    checked={rule.enabled}
                    onCheckedChange={enabled => handleRuleToggle(rule, enabled)}
                    disabled={!config.safety_enabled}
                  />
                  <div className="min-w-0">
                    <p className="text-sm font-medium truncate">{getRuleLabels(rule).name}</p>
                    <p className="text-xs text-muted-foreground truncate">
                      {getRuleLabels(rule).description}
                    </p>
                  </div>
                </div>
                <span className="text-xs bg-muted px-2 py-1 rounded">
                  {rule.action === 'block'
                    ? t('interceptor.safety.action.block')
                    : rule.action === 'warn'
                      ? t('interceptor.safety.action.warn')
                      : t('interceptor.safety.action.confirm')}
                </span>
              </div>
            ))}
          </div>
        </div>

        <LicenseGate feature="custom_safety_rules">
          <div className="pt-4 border-t border-border">
            <div className="flex items-center justify-between mb-3">
              <Label className="text-sm font-medium">{t('interceptor.safety.customRules')}</Label>
              <Button
                variant="outline"
                size="sm"
                onClick={handleAddRule}
                disabled={!config.safety_enabled}
              >
                <Plus className="w-3 h-3 mr-1" />
                {t('interceptor.safety.addRule')}
              </Button>
            </div>

            {customRules.length === 0 ? (
              <p className="text-sm text-muted-foreground text-center py-4">
                {t('interceptor.safety.noRules')}
              </p>
            ) : (
              <div className="space-y-2">
                {customRules.map(rule => (
                  <div
                    key={rule.id}
                    className="flex items-center justify-between p-3 rounded-lg border border-border bg-muted/30"
                  >
                    <div className="flex items-center gap-3 flex-1 min-w-0">
                      <Switch
                        checked={rule.enabled}
                        onCheckedChange={enabled => handleRuleToggle(rule, enabled)}
                        disabled={!config.safety_enabled}
                      />
                      <div className="min-w-0">
                        <p className="text-sm font-medium truncate">{getRuleLabels(rule).name}</p>
                        <p className="text-xs text-muted-foreground truncate">
                          {getRuleLabels(rule).description}
                        </p>
                      </div>
                    </div>
                    <div className="flex items-center gap-1 shrink-0">
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => handleEditRule(rule)}
                        disabled={!config.safety_enabled}
                      >
                        {t('common.edit')}
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => handleRuleDelete(rule.id)}
                        disabled={!config.safety_enabled}
                      >
                        <Trash2 className="w-4 h-4 text-destructive" />
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        </LicenseGate>
      </Section>

      {showRuleEditor && (
        <SafetyRuleEditor
          rule={editingRule}
          onSave={handleRuleSave}
          onCancel={() => {
            setShowRuleEditor(false);
            setEditingRule(null);
          }}
        />
      )}
    </div>
  );
}
