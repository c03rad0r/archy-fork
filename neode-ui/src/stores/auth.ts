import { clearRecentFiles } from '@/composables/useRecentFiles'
import { useCloudStore } from './cloud'
import { useCloudSourcesStore } from './cloudSources'
import { usePeerPreviewsStore } from './peerPreviews'
// Authentication store — login, logout, session management

import { defineStore } from 'pinia'
import { ref, watch } from 'vue'
import { useAudioPlayer } from '@/composables/useAudioPlayer'
import { rpcClient } from '../api/rpc-client'
import { useSyncStore } from './sync'
import { useResourcesStore } from './resources'
import { clearAppLaunchPolicy, suspendAppLaunchPolicy, resumeAppLaunchPolicy } from '../views/discover/curatedApps'

export const useAuthStore = defineStore('auth', () => {
  // State
  const isAuthenticated = ref(localStorage.getItem('neode-auth') === 'true')
  // Distinct from visibility and catalog expiry: terminal logout intent.
  const sessionClosed = ref(false)
  watch(isAuthenticated, authenticated => { if (!authenticated) useAudioPlayer().stop() }, { flush: 'sync' })
  const isLoading = ref(false)
  const error = ref<string | null>(null)
  let sessionValidated = false
  let sessionGeneration = 0
  let pendingLogouts = 0
  let loginAttempt = 0
  let totpAttempt: number | null = null

  // Actions
  async function login(password: string): Promise<{ requires_totp?: boolean; signer?: boolean }> {
    if (pendingLogouts) throw new Error('Logout pending')
    totpAttempt = null
    const attempt = ++loginAttempt
    const generation = sessionGeneration
    isLoading.value = true
    error.value = null

    try {
      const result = await rpcClient.login(password)
      if (pendingLogouts || generation !== sessionGeneration) throw new Error('Session superseded by logout')
      if (attempt !== loginAttempt) throw new Error('Login attempt superseded')
      if (result && result.requires_totp) {
        totpAttempt = attempt
        return result.signer ? { requires_totp: true, signer: true } : { requires_totp: true }
      }

      resumeAppLaunchPolicy()
      sessionClosed.value = false
      isAuthenticated.value = true
      sessionValidated = true
      try { localStorage.setItem('neode-auth', 'true') } catch { /* localStorage full or unavailable */ }

      const sync = useSyncStore()

      // Initialize data structure immediately so dashboard can render
      await sync.initializeData()

      // Verify session cookies are established before WebSocket connect.
      // Without this, the WS upgrade can race ahead of cookie processing → 401.
      try {
        await rpcClient.call({ method: 'server.echo', params: { message: 'session-ready' } })
      } catch {
        // Non-fatal: WS reconnect logic will handle it
      }

      // Connect WebSocket in background
      sync.connectWebSocket().catch((err) => {
        if (import.meta.env.DEV) console.warn('[Store] WebSocket connection failed after login, will retry:', err)
      })
      return {}
    } catch (err) {
      error.value = err instanceof Error ? err.message : 'Login failed'
      throw err
    } finally {
      isLoading.value = false
    }
  }

  async function completeLoginAfterTotp(verify: () => Promise<unknown>): Promise<void> {
    if (pendingLogouts) throw new Error('Logout pending')
    // Capture ownership before starting either TOTP or backup verification.
    // A response must never borrow a replacement challenge's identity.
    const attempt = totpAttempt
    const generation = sessionGeneration
    if (attempt === null) throw new Error('No current TOTP login')
    await verify()
    if (pendingLogouts || generation !== sessionGeneration || attempt !== totpAttempt) {
      throw new Error('TOTP login superseded')
    }
    totpAttempt = null
    resumeAppLaunchPolicy()
    sessionClosed.value = false
    isAuthenticated.value = true
    sessionValidated = true
    try { localStorage.setItem('neode-auth', 'true') } catch { /* localStorage full or unavailable */ }

    const sync = useSyncStore()
    await sync.initializeData()

    // Verify session cookies are established before WebSocket connect
    try {
      await rpcClient.call({ method: 'server.echo', params: { message: 'session-ready' } })
    } catch {
      // Non-fatal: WS reconnect logic will handle it
    }

    sync.connectWebSocket().catch((err) => {
      if (import.meta.env.DEV) console.warn('[Store] WebSocket connection failed after TOTP login, will retry:', err)
    })
  }

  /** Capture ownership before the remote signer can approve, including late replies. */
  function beginSignerLogin(): () => Promise<void> {
    if (pendingLogouts) throw new Error('Logout pending')
    const attempt = ++loginAttempt
    const generation = sessionGeneration
    const requireOwner = () => {
      if (pendingLogouts || generation !== sessionGeneration || attempt !== loginAttempt) {
        throw new Error('Signer login superseded')
      }
    }
    return async () => {
      requireOwner()
      // A successful prompt is not itself proof of an authenticated cookie.
      await rpcClient.call({ method: 'system.get-hostname' })
      requireOwner()
      totpAttempt = null
      resumeAppLaunchPolicy()
      sessionClosed.value = false
      isAuthenticated.value = true
      sessionValidated = true
      try { localStorage.setItem('neode-auth', 'true') } catch { /* unavailable storage */ }
      const sync = useSyncStore()
      await sync.initializeData()
      requireOwner()
      sync.connectWebSocket().catch(() => {})
    }
  }

  async function logout(): Promise<void> {
    ++pendingLogouts
    ++sessionGeneration
    totpAttempt = null
    suspendAppLaunchPolicy()
    sessionClosed.value = true
    useAudioPlayer().stop()
    const sync = useSyncStore()
    try {
      await rpcClient.logout()
    } catch (err) {
      if (import.meta.env.DEV) console.error('Logout error:', err)
    } finally {
      clearAppLaunchPolicy()
      isAuthenticated.value = false
      sessionValidated = false
      localStorage.removeItem('neode-auth')
      sync.resetOnLogout()
      // Purge every cached resource (memory + sessionStorage) regardless of
      // whether the server-side logout RPC succeeded — a failed remote
      // logout must not leave a locally-cached payload behind (T-02-02).
      useResourcesStore().clearAll()
      usePeerPreviewsStore().reset()
      useCloudSourcesStore().reset()
      useCloudStore().reset()
      clearRecentFiles()
      --pendingLogouts
    }
  }

  async function checkSession(options: {
    allowCookieWithoutLocalMarker?: boolean
    bootstrapDashboard?: boolean
  } = {}): Promise<boolean> {
    if (pendingLogouts) return false
    const generation = sessionGeneration
    // `neode-auth` is only a client-side hint; the HttpOnly session cookie is
    // the authority. Most dashboard navigations deliberately require the hint
    // so logging out does not immediately resurrect a still-expiring cookie.
    // The contained tab signer is the exception: an app-gate login happens on
    // the app's port and sets the shared host cookie, but cannot set dashboard-
    // origin localStorage. Let that route validate the real cookie explicitly.
    if (!options.allowCookieWithoutLocalMarker && !localStorage.getItem('neode-auth')) {
      return false
    }

    try {
      // Unlike public `server.echo`, this implemented read-only method requires
      // a valid session while remaining CSRF-exempt. That makes checkSession a
      // real authentication check, including for the app-gate cookie bootstrap.
      await rpcClient.call({ method: 'system.get-hostname' })
      if (pendingLogouts || generation !== sessionGeneration) return false
      resumeAppLaunchPolicy()
      sessionClosed.value = false
      isAuthenticated.value = true
      sessionValidated = true
      try { localStorage.setItem('neode-auth', 'true') } catch { /* localStorage full or unavailable */ }

      // The hidden signer broker only needs proof of the session cookie. Do
      // not make its first consent prompt wait for a full dashboard snapshot
      // and WebSocket connection; a normal dashboard check keeps this default.
      if (options.bootstrapDashboard !== false) {
        const sync = useSyncStore()
        await sync.initializeData()

        sync.connectWebSocket().catch((err) => {
          if (import.meta.env.DEV) console.warn('[Store] WebSocket reconnection failed, will retry:', err)
        })
      }

      return true
    } catch (err) {
      if (import.meta.env.DEV) console.error('[Store] Session check failed:', err)
      localStorage.removeItem('neode-auth')
      isAuthenticated.value = false
      sessionValidated = false

      const sync = useSyncStore()
      sync.resetOnLogout()
      return false
    }
  }

  function needsSessionValidation(): boolean {
    return isAuthenticated.value && !sessionValidated
  }

  return {
    // State
    isAuthenticated,
    sessionClosed,
    isLoading,
    error,

    // Actions
    login,
    completeLoginAfterTotp,
    beginSignerLogin,
    logout,
    checkSession,
    needsSessionValidation,
  }
})
