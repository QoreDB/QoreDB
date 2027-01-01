// SPDX-License-Identifier: Apache-2.0

import { createContext, type ReactNode, useCallback, useContext, useEffect, useState } from 'react';
import type { LicenseStatus, LicenseTier, ProFeature } from '@/lib/license';
import {
  activateLicense,
  isFeatureEnabled as checkFeature,
  deactivateLicense,
  devSetLicenseTier,
  getBillingPortalUrl,
  getLicenseStatus,
  refreshLicense,
} from '@/lib/license';
import { openExternal } from '@/lib/transport';

export interface LicenseContextValue {
  status: LicenseStatus;
  loading: boolean;
  tier: LicenseTier;
  proActivation: ProActivationEvent | null;
  isFeatureEnabled: (feature: ProFeature) => boolean;
  activate: (key: string) => Promise<LicenseStatus>;
  deactivate: () => Promise<void>;
  refresh: () => Promise<LicenseStatus>;
  openBillingPortal: () => Promise<void>;
  dismissProActivation: () => void;
  /** Dev-only: override the tier. null to clear. */
  devSetTier: (tier: LicenseTier | null) => Promise<void>;
}

export interface ProActivationEvent {
  id: number;
  tier: Exclude<LicenseTier, 'core'>;
  email: string | null;
}

const DEFAULT_STATUS: LicenseStatus = {
  tier: 'core',
  email: null,
  payment_id: null,
  issued_at: null,
  expires_at: null,
  is_expired: false,
  seats: null,
  is_founder: false,
};

const LICENSE_STATUS_RETRY_DELAYS_MS = [0, 250, 1000, 2500];

const LicenseContext = createContext<LicenseContextValue | null>(null);

function activePaidTier(status: LicenseStatus): Exclude<LicenseTier, 'core'> | null {
  if (status.tier === 'core' || status.is_expired) return null;
  return status.tier;
}

async function loadLicenseStatus(): Promise<LicenseStatus> {
  let lastError: unknown;
  for (const delay of LICENSE_STATUS_RETRY_DELAYS_MS) {
    if (delay > 0) {
      await new Promise(resolve => window.setTimeout(resolve, delay));
    }
    try {
      return await getLicenseStatus();
    } catch (error) {
      lastError = error;
    }
  }
  throw lastError;
}

export function LicenseProvider({ children }: { children: ReactNode }) {
  const [status, setStatus] = useState<LicenseStatus>(DEFAULT_STATUS);
  const [loading, setLoading] = useState(true);
  const [proActivation, setProActivation] = useState<ProActivationEvent | null>(null);

  useEffect(() => {
    loadLicenseStatus()
      .then(setStatus)
      .catch(error => console.warn('Failed to load the stored license', error))
      .finally(() => setLoading(false));
  }, []);

  // The application can stay open past the end of a subscription.
  useEffect(() => {
    if (!status.expires_at || status.is_expired) return;
    const timer = window.setInterval(() => {
      if (Date.now() < Date.parse(status.expires_at ?? '')) return;
      getLicenseStatus()
        .then(setStatus)
        .catch(error => console.warn('Failed to read the license again', error));
    }, 60_000);
    return () => window.clearInterval(timer);
  }, [status]);

  const activate = useCallback(
    async (key: string): Promise<LicenseStatus> => {
      const previousTier = activePaidTier(status);
      const result = await activateLicense(key);
      const nextTier = activePaidTier(result);
      setStatus(result);
      if (!previousTier && nextTier) {
        setProActivation({
          id: Date.now(),
          tier: nextTier,
          email: result.email,
        });
      }
      return result;
    },
    [status]
  );

  const deactivate = useCallback(async () => {
    await deactivateLicense();
    setStatus(DEFAULT_STATUS);
    setProActivation(null);
  }, []);

  const refresh = useCallback(async (): Promise<LicenseStatus> => {
    const result = await refreshLicense();
    setStatus(result);
    return result;
  }, []);

  const openBillingPortal = useCallback(async () => {
    const url = await getBillingPortalUrl();
    await openExternal(url);
  }, []);

  const devSetTier = useCallback(
    async (tier: LicenseTier | null) => {
      try {
        const previousTier = activePaidTier(status);
        const result = await devSetLicenseTier(tier);
        const nextTier = activePaidTier(result);
        setStatus(result);
        if (!previousTier && nextTier) {
          setProActivation({
            id: Date.now(),
            tier: nextTier,
            email: result.email,
          });
        }
      } catch {
        // Silently fail in release builds
      }
    },
    [status]
  );

  const dismissProActivation = useCallback(() => {
    setProActivation(null);
  }, []);

  const isEnabled = useCallback(
    (feature: ProFeature) => checkFeature(status.tier, feature),
    [status.tier]
  );

  return (
    <LicenseContext.Provider
      value={{
        status,
        loading,
        tier: status.tier,
        proActivation,
        isFeatureEnabled: isEnabled,
        activate,
        deactivate,
        refresh,
        openBillingPortal,
        dismissProActivation,
        devSetTier,
      }}
    >
      {children}
    </LicenseContext.Provider>
  );
}

export function useLicense(): LicenseContextValue {
  const ctx = useContext(LicenseContext);
  if (!ctx) throw new Error('useLicense must be used within LicenseProvider');
  return ctx;
}
