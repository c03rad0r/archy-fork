export interface HostOsInfo {
  available: boolean
  os?: string | null
  running_kernel?: string | null
  cached_package_updates?: number | null
  observed_at?: string
}

// Missing, stale or malformed owner observations must never become success.
export function osUpdatePresentation(value: unknown) {
  const unknown = {
    label: 'OS update status unavailable', installedOs: 'Unknown', installedKernel: 'Unknown', runningKernel: 'Unknown',
    rebootRequired: 'Unknown', postBootVerified: 'Not verified',
    action: 'Refresh status. If it remains unavailable, ask the administrator to check the protected OS updater.',
  }
  if (!value || typeof value !== 'object') return unknown
  const s = value as Record<string, unknown>
  const labels: Record<string, string> = {
    UNSUPPORTED: 'OS updater upgrade required',
    UNKNOWN: 'OS update outcome unknown',
    NO_OS_TRANSACTION: 'No OS update transaction',
    PREPARE: 'Preparing OS update',
    DOWNLOAD: 'Downloading Debian packages',
    VERIFIED: 'OS packages verified for installation',
    APPLY_INTENT: 'OS package installation started',
    VERIFY: 'Verifying installed Debian packages',
    REBOOT_REQUIRED: 'Packages installed — reboot required',
    POSTBOOT_CONFIRMED: 'OS update verified after boot',
    RECONCILIATION_REQUIRED: 'OS update needs administrator recovery',
  }
  if (s.version !== 1 || typeof s.supported !== 'boolean' || typeof s.phase !== 'string' || !labels[s.phase]) return unknown
  // Explicit owner uncertainty is recovery even when qualification failed.
  // Only the API's missing-extension sentinel is a known legacy refusal.
  const state = s.phase === 'UNKNOWN' ? 'UNKNOWN' : s.supported ? s.phase : 'UNSUPPORTED'
  const text = (v: unknown) => typeof v === 'string' && v.length > 0 && v.length <= 256 ? v : 'Unknown'
  // Only the independently observed post-boot state can claim verification.
  const verified = state === 'POSTBOOT_CONFIRMED' && s.post_boot_verified === true && s.reboot_required === false &&
    typeof s.installed_kernel === 'string' && s.installed_kernel === s.running_kernel
  if (state === 'POSTBOOT_CONFIRMED' && !verified) return unknown
  if (state === 'REBOOT_REQUIRED' && s.reboot_required !== true) return unknown
  return {
    label: labels[state], installedOs: text(s.installed_os), installedKernel: text(s.installed_kernel), runningKernel: text(s.running_kernel),
    rebootRequired: s.reboot_required === true ? 'Yes' : s.reboot_required === false ? 'No' : 'Unknown',
    postBootVerified: verified ? 'Verified' : 'Not verified',
    action: state === 'UNSUPPORTED'
      ? 'Ask the administrator to provision the supported protected OS updater, then check again.'
      : state === 'REBOOT_REQUIRED'
        ? 'Kernel activation is not yet verified. Reboot only through a separately approved power operation.'
        : ['RECONCILIATION_REQUIRED', 'UNKNOWN'].includes(state)
          ? 'Ask the administrator to inspect the retained package journal. Packages may be partially installed; application rollback does not roll back Debian packages.'
          : verified ? 'Running kernel and installed packages were verified after boot.'
            : 'Package installation and kernel activation are tracked separately. Updates do not automatically reboot.',
  }
}
