import { PackageState, type PackageDataEntry } from '@/types/api'
import { filterEntriesForTab } from '../apps/appsConfig'

/** Home must count the same user-facing apps as My Apps, not raw containers. */
export function summariseHomeApps(packages: Record<string, PackageDataEntry>) {
  const entries = filterEntriesForTab(Object.entries(packages), 'apps', 'all')
    .filter(([, pkg]) => pkg.state !== PackageState.Installing)
  return {
    entries,
    installed: entries.length,
    running: entries.filter(([, pkg]) => pkg.state === PackageState.Running).length,
  }
}
