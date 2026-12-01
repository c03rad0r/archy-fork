// Server store — computed server state and RPC action proxies

import { defineStore } from 'pinia'
import { computed, ref, watch } from 'vue'
import { rpcClient } from '../api/rpc-client'
import { useSyncStore } from './sync'
import { useCloudSourcesStore } from './cloudSources'
import type { InstallProgress } from '../views/marketplace/marketplaceData'
import type { InstallPhase } from '../types/api'

/**
 * Stage labels describe the work in progress. Percentages are only shown
 * when the backend reports real byte counts; stage changes are not a measure
 * of elapsed work and must not be presented as one.
 */
const PHASE_INFO: Record<InstallPhase, { message: string; status: InstallProgress['status'] }> = {
  'preparing':          { message: 'Checking requirements…', status: 'installing' },
  'pulling-image':      { message: 'Downloading image…', status: 'downloading' },
  'building-image':     { message: 'Building app image on this node…', status: 'installing' },
  'preparing-app':      { message: 'Preparing app…', status: 'installing' },
  'creating-container': { message: 'Setting up app…', status: 'installing' },
  'starting-container': { message: 'Starting app…', status: 'starting' },
  'waiting-healthy':    { message: 'Checking app health…', status: 'starting' },
  'post-install':       { message: 'Finishing setup…', status: 'installing' },
  'done':               { message: 'Installed', status: 'complete' },
}

export const useServerStore = defineStore('server', () => {
  const sync = useSyncStore()

  // Discover supported file apps when they become ready, including installs
  // completed in another tab. Discovery preserves explicit disconnections.
  watch(() => ['nextcloud', 'immich'].filter(id => sync.packages?.[id]?.state === 'running').join(','), (running) => {
    if (running) void useCloudSourcesStore().refresh(true)
  }, { immediate: true })


  // Global install/uninstall tracking — persists across navigation
  const installingApps = ref<Map<string, InstallProgress>>(new Map())
  const uninstallingApps = ref<Set<string>>(new Set())
  const observedInstalls = new Set<string>()
  const seenInstallFailures = new Set<string>()

  // Watch WebSocket data for real install progress — runs globally, not just on Marketplace page
  watch(() => sync.packages, (packages) => {
    if (!packages) return
    for (const [appId, pkg] of Object.entries(packages)) {
      if ((pkg.state as string) === 'installing' || (pkg.state as string) === 'updating') {
        observedInstalls.add(appId)
        // Backend confirms it's installing — update or create tracking entry
        if (!installingApps.value.has(appId)) {
          installingApps.value.set(appId, {
            id: appId,
            title: pkg.manifest?.title || appId,
            status: 'downloading',
            progress: null,
            message: 'Installing…',
            attempt: 0,
          })
        }
        const progress = pkg['install-progress']
        if (progress) {
          const current = installingApps.value.get(appId)!
          // Use the current operation for the label and byte counts for percentages.
          if (progress.phase) {
            const info = PHASE_INFO[progress.phase]
            if (info) {
              const hasBytes = progress.phase === 'pulling-image' && progress.size > 0 && progress.downloaded >= 0
              const byteProgress = hasBytes
                ? Math.min(Math.round((progress.downloaded / progress.size) * 100), 99)
                : null
              // Show explicit message when set (e.g. install-fail descriptions
              // surfaced via install_progress.message) — otherwise PHASE_INFO label.
              const label = progress.message || info.message
              installingApps.value.set(appId, {
                ...current,
                status: info.status,
                progress: byteProgress,
                message: label,
              })
              continue
            }
          }
          // No phase but message is set (install-fail path) — show the message
          // even if PHASE_INFO doesn't apply. Status stays whatever the watcher
          // currently has.
          if (progress.message) {
            installingApps.value.set(appId, {
              ...current,
              message: progress.message,
            })
            continue
          }
          // Fallback: byte counters (rare — podman usually doesn't
          // emit parseable progress on a piped stderr).
          const pct = progress.size > 0 ? Math.round((progress.downloaded / progress.size) * 100) : 0
          const downloadedMB = (progress.downloaded / (1024 * 1024)).toFixed(1)
          const totalMB = (progress.size / (1024 * 1024)).toFixed(1)
          let message = 'Downloading…'
          if (progress.size > 1024 && pct < 100) {
            message = `Downloading: ${downloadedMB} / ${totalMB} MB (${pct}%)`
          } else if (pct >= 100 || (progress.size > 0 && progress.downloaded >= progress.size)) {
            message = 'Installing package…'
          }
          installingApps.value.set(appId, {
            ...current,
            status: pct >= 100 ? 'installing' : 'downloading',
            progress: progress.size > 0 ? Math.min(pct, 99) : null,
            message,
          })
        }
      } else if (installingApps.value.has(appId)) {
        const state = pkg.state as string
        // Only clear when app is fully running or definitively stopped — not during 'starting' transition
        if (state === 'running' || state === 'stopped' || state === 'exited') {
          installingApps.value.delete(appId)
        }
      }

      if ((pkg.state as string) === 'removing') {
        uninstallingApps.value.add(appId)
      } else if (uninstallingApps.value.has(appId)) {
        uninstallingApps.value.delete(appId)
      }
    }
    // A refused install removes its temporary package entry. A missed error
    // notification must never leave a spinner after the next snapshot.
    for (const id of observedInstalls) {
      if (!(id in packages)) {
        if (installingApps.value.get(id)?.status !== 'error') installingApps.value.delete(id)
        observedInstalls.delete(id)
      } else if (!['installing', 'updating'].includes(packages[id]!.state)) {
        observedInstalls.delete(id)
      }
    }
    // Clear uninstallingApps when the container disappears from backend data
    for (const appId of uninstallingApps.value) {
      if (packages && !(appId in packages)) {
        uninstallingApps.value.delete(appId)
      }
    }
  }, { deep: true, immediate: true })

  // Async package.install returns before work starts. Failures arrive later as
  // app-scoped notifications, often after the backend has removed package-data.
  watch(() => sync.data?.notifications, (notifications) => {
    for (const notification of notifications ?? []) {
      if (notification.level !== 'error' || !notification.app_id ||
          !/^(install-failed|install-deps)-/.test(notification.id) ||
          seenInstallFailures.has(`${notification.id}:${notification.timestamp}`)) continue
      const timestamp = Date.parse(notification.timestamp)
      const age = Date.now() - timestamp
      if (!Number.isFinite(timestamp) || age < 0 || age > 30 * 60_000) continue
      seenInstallFailures.add(`${notification.id}:${notification.timestamp}`)
      if (seenInstallFailures.size > 256) {
        const oldest = seenInstallFailures.values().next().value
        if (oldest) seenInstallFailures.delete(oldest)
      }
      const appId = notification.app_id
      const current = installingApps.value.get(appId)
      if (['running', 'installing', 'updating'].includes(sync.packages[appId]?.state ?? '')) continue
      const manifestTitle = sync.packages[appId]?.manifest?.title
      installingApps.value.set(appId, {
        id: appId,
        title: current?.title || manifestTitle || appId,
        status: 'error',
        progress: null,
        message: notification.message || notification.title || `Could not install ${appId}`,
        attempt: current?.attempt ?? 0,
      })

    }
  }, { deep: true, immediate: true })

  function setInstallProgress(appId: string, progress: Partial<InstallProgress> & { id: string; title: string }) {
    const existing = installingApps.value.get(appId)
    installingApps.value.set(appId, {
      status: 'downloading',
      progress: null,
      message: 'Preparing...',
      attempt: 0,
      ...existing,
      ...progress,
    })
  }

  function clearInstallProgress(appId: string) {
    installingApps.value.delete(appId)
  }

  function isInstalling(appId: string): boolean {
    return installingApps.value.get(appId)?.status !== 'error' && installingApps.value.has(appId)
  }

  // Computed — derived from sync store's data
  const serverName = computed(() => sync.serverInfo?.name || 'Archipelago')
  const isRestarting = computed(() => sync.serverInfo?.['status-info']?.restarting || false)
  const isShuttingDown = computed(() => sync.serverInfo?.['status-info']?.['shutting-down'] || false)
  const isOffline = computed(() => !sync.isConnected || isRestarting.value || isShuttingDown.value)

  // Package actions. install/uninstall/update are async on the backend:
  // the RPC returns immediately with { status: 'installing'|'removing'|'updating',
  // package_id } after flipping state, and the real work runs in a spawn.
  // Progress is streamed via the WebSocket state push, not the RPC response.
  async function installPackage(
    id: string,
    marketplaceUrl: string,
    version: string,
  ): Promise<{ status: string; package_id: string }> {
    return rpcClient.installPackage(id, marketplaceUrl, version)
  }

  async function uninstallPackage(
    id: string,
    options: { preserveData?: boolean } = {},
  ): Promise<{ status: string; package_id: string }> {
    return rpcClient.uninstallPackage(id, options)
  }

  async function startPackage(id: string): Promise<void> {
    return rpcClient.startPackage(id)
  }

  async function stopPackage(id: string): Promise<void> {
    return rpcClient.stopPackage(id)
  }

  async function restartPackage(id: string): Promise<void> {
    return rpcClient.restartPackage(id)
  }

  async function updatePackage(id: string): Promise<{ status: string; package_id: string }> {
    return rpcClient.updatePackage(id)
  }

  // Server actions
  async function updateServer(marketplaceUrl: string): Promise<'updating' | 'no-updates'> {
    return rpcClient.updateServer(marketplaceUrl)
  }

  async function restartServer(): Promise<void> {
    return rpcClient.restartServer()
  }

  async function shutdownServer(): Promise<void> {
    return rpcClient.shutdownServer()
  }

  async function getMetrics(): Promise<Record<string, unknown>> {
    return rpcClient.getMetrics()
  }

  // Marketplace actions
  async function getMarketplace(url: string): Promise<Record<string, unknown>> {
    return rpcClient.getMarketplace(url)
  }

  function updateServerName(name: string) {
    if (sync.data?.['server-info']) {
      sync.data['server-info'].name = name
    }
  }

  return {
    // Computed
    serverName,
    isRestarting,
    isShuttingDown,
    isOffline,

    // Install/uninstall tracking (global, persists across navigation)
    installingApps,
    setInstallProgress,
    clearInstallProgress,
    isInstalling,
    uninstallingApps,

    // Actions
    installPackage,
    uninstallPackage,
    startPackage,
    stopPackage,
    restartPackage,
    updatePackage,
    updateServer,
    restartServer,
    shutdownServer,
    getMetrics,
    getMarketplace,
    updateServerName,
  }
})
