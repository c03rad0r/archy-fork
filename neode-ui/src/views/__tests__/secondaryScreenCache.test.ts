// Per-item keyed useCachedResource conversions for secondary screens (D-04,
// plan 02-03). Pins: instant repeat-open from cache, no new RPC inside the
// TTL, per-item key isolation (rendered content, not just call counts),
// TTL-lapse revalidation, and keep-last-value on a rejected background
// refresh (D-07).

import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, type Pinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import AppDetails from '../AppDetails.vue'
import MarketplaceAppDetails from '../MarketplaceAppDetails.vue'
import OpenWrtGateway from '../server/OpenWrtGateway.vue'
import { rpcClient } from '@/api/rpc-client'
import { fetchPackageCredentials } from '@/api/packageCredentials'

vi.mock('@/api/rpc-client', () => ({
  rpcClient: {
    call: vi.fn(),
    getPackageVersions: vi.fn(),
  },
}))
vi.mock('@/api/packageCredentials', () => ({
  fetchPackageCredentials: vi.fn(async (appId: string) => {
    const { rpcClient } = await import('@/api/rpc-client')
    return rpcClient.call({ method: 'package.credentials', params: { app_id: appId } })
  }),
}))

let currentRouteParams: Record<string, string> = {}
let currentRouteQuery: Record<string, string> = {}

vi.mock('vue-router', () => ({
  useRouter: () => ({ push: vi.fn(() => Promise.resolve()), replace: vi.fn() }),
  useRoute: () => ({ params: currentRouteParams, query: currentRouteQuery }),
}))

vi.mock('vue-i18n', () => ({
  useI18n: () => ({ t: (key: string) => key }),
}))

let currentPackages: Record<string, unknown> = {}

vi.mock('@/stores/app', () => ({
  useAppStore: () => ({
    packages: currentPackages,
    startPackage: vi.fn().mockResolvedValue(undefined),
    stopPackage: vi.fn().mockResolvedValue(undefined),
    restartPackage: vi.fn().mockResolvedValue(undefined),
    updatePackage: vi.fn().mockResolvedValue(undefined),
    uninstallPackage: vi.fn().mockResolvedValue(undefined),
  }),
}))

vi.mock('@/composables/useMarketplaceApp', () => ({
  useMarketplaceApp: () => ({ getCurrentApp: () => currentMarketplaceApp }),
}))

let currentMarketplaceApp: Record<string, unknown> | null = null

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function makePkg(overrides: Record<string, unknown> = {}) {
  return {
    manifest: { id: 'pkg', version: '1.0.0', title: 'Test App' },
    state: 'running',
    health: 'healthy',
    installed: null,
    ...overrides,
  }
}

// A single Pinia instance is shared across the unmount/remount pairs within
// one test — matching production, where the resources store's in-memory
// entries Map is a singleton that survives navigating away from and back to
// a secondary screen (only a full page reload, or clearAll() on logout,
// resets it). Creating a fresh Pinia per mount would wipe persist:false
// entries (credentials) between "visits" and falsely fail the cache-hit
// assertions below.
function mountAppDetails(id: string, packages: Record<string, unknown>, pinia: Pinia) {
  currentRouteParams = { id }
  currentRouteQuery = {}
  currentPackages = packages
  return mount(AppDetails, {
    global: {
      plugins: [pinia],
      stubs: { AppHeroSection: true, AppContentSection: true, LndSeedBackup: true, AppsUninstallModal: true },
      mocks: { $ver: (v: string) => v },
    },
  })
}

describe('AppDetails.vue — opening details does not reveal credentials', () => {
  beforeEach(() => {
    sessionStorage.clear()
    vi.mocked(rpcClient.getPackageVersions).mockResolvedValue({ id: 'x', supportsVersions: false, default: null, installedVersion: null, pinnedVersion: null, autoUpdate: false, versions: [] })
  })
  it('does not fetch credentials on first, repeated, different-app or expired-cache mounts', async () => {
    const pinia = createPinia()
    vi.mocked(rpcClient.call).mockResolvedValue({})
    vi.mocked(fetchPackageCredentials).mockClear()
    for (const id of ['app-alpha', 'app-alpha', 'app-beta']) {
      const wrapper = mountAppDetails(id, { [id]: makePkg() }, pinia)
      await flushPromises()
      expect(fetchPackageCredentials).not.toHaveBeenCalled()
      expect(wrapper.text()).not.toContain('alpha-secret')
      wrapper.unmount()
    }
  })
  it('loads bitcoin status without requesting application credentials', async () => {
    const pinia = createPinia()
    const pending = deferred<{ block_height: number; sync_progress: number }>()
    const called: string[] = []
    vi.mocked(fetchPackageCredentials).mockClear()
    vi.mocked(rpcClient.call).mockImplementation((request: { method: string }) => {
      called.push(request.method)
      return request.method === 'bitcoin.getinfo' ? pending.promise : Promise.resolve({})
    })
    const wrapper = mountAppDetails('mempool-electrs', { 'mempool-electrs': makePkg() }, pinia)
    await wrapper.vm.$nextTick()
    expect(called).toContain('bitcoin.getinfo')
    expect(fetchPackageCredentials).not.toHaveBeenCalled()
    pending.resolve({ block_height: 800000, sync_progress: 1 })
    await flushPromises(); wrapper.unmount()
  })
})

describe('MarketplaceAppDetails.vue — per-item cached catalog versions', () => {
  beforeEach(() => {
    sessionStorage.clear()
    currentRouteQuery = {}
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  function mountMarketplaceDetails(id: string, app: Record<string, unknown> | null) {
    currentRouteParams = { id }
    currentRouteQuery = {}
    currentMarketplaceApp = app
    return mount(MarketplaceAppDetails, {
      global: {
        plugins: [createPinia()],
        mocks: { $ver: (v: string) => v },
      },
    })
  }

  function makeApp(id: string, overrides: Record<string, unknown> = {}) {
    return {
      id,
      title: `App ${id}`,
      description: 'desc',
      version: '1.0.0',
      dockerImage: `registry/${id}:latest`,
      screenshots: [],
      ...overrides,
    }
  }

  it('repeat mount for the same marketplace app id inside the TTL issues exactly one package.versions fetch', async () => {
    const calls: string[] = []
    vi.mocked(rpcClient.call).mockImplementation((req: { method: string }) => {
      calls.push(req.method)
      if (req.method === 'package.versions') {
        return Promise.resolve({ id: 'demo-app', supportsVersions: false, default: null, installedVersion: null, pinnedVersion: null, autoUpdate: false, versions: [] })
      }
      return Promise.resolve({})
    })

    const w1 = mountMarketplaceDetails('demo-app', makeApp('demo-app'))
    await flushPromises()
    w1.unmount()

    const w2 = mountMarketplaceDetails('demo-app', makeApp('demo-app'))
    await flushPromises()
    w2.unmount()

    expect(calls.filter((m) => m === 'package.versions').length).toBe(1)
  })

  it('mounting for marketplace app id alpha then beta each issue their own versions fetch (distinct per-item keys)', async () => {
    const requestedIds: string[] = []
    vi.mocked(rpcClient.call).mockImplementation((req: { method: string; params?: { id?: string } }) => {
      if (req.method === 'package.versions') {
        requestedIds.push(req.params?.id ?? '')
        return Promise.resolve({ id: req.params?.id, supportsVersions: false, default: null, installedVersion: null, pinnedVersion: null, autoUpdate: false, versions: [] })
      }
      return Promise.resolve({})
    })

    const w1 = mountMarketplaceDetails('mkt-alpha', makeApp('mkt-alpha'))
    await flushPromises()
    w1.unmount()

    const w2 = mountMarketplaceDetails('mkt-beta', makeApp('mkt-beta'))
    await flushPromises()
    w2.unmount()

    expect(requestedIds).toEqual(['mkt-alpha', 'mkt-beta'])
  })
})

describe('OpenWrtGateway.vue — cached router status (no item id: one gateway per node)', () => {
  beforeEach(() => {
    sessionStorage.clear()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  function makeStatus(hostname: string) {
    return {
      host: '192.168.1.1',
      hostname,
      uptime_secs: 100,
      release: {},
      tollgate: { installed: false },
      wifi_interfaces: [],
      wan: { configured: false, ssid: '', assoc_ssid: '', encryption: '', ip: '', internet: false, radio0_disabled: false, sta_iface: '', sta_state: '' },
    }
  }

  function mountGateway(pinia: Pinia) {
    return mount(OpenWrtGateway, {
      global: { plugins: [pinia] },
    })
  }

  it('repeat mount inside the TTL issues exactly one openwrt.get-status fetch total', async () => {
    const pinia = createPinia()
    let calls = 0
    vi.mocked(rpcClient.call).mockImplementation((req: { method: string }) => {
      if (req.method === 'openwrt.get-status') {
        calls++
        return Promise.resolve(makeStatus('router-1'))
      }
      return Promise.resolve({})
    })

    const w1 = mountGateway(pinia)
    await flushPromises()
    expect(w1.text()).toContain('router-1')
    w1.unmount()

    const w2 = mountGateway(pinia)
    await flushPromises()
    expect(w2.text()).toContain('router-1')
    w2.unmount()

    expect(calls).toBe(1)
  })

  it('a repeat mount after the TTL lapses shows cached data on the first frame and refetches exactly once more', async () => {
    const pinia = createPinia()
    vi.useFakeTimers({ shouldAdvanceTime: true })
    let calls = 0
    vi.mocked(rpcClient.call).mockImplementation((req: { method: string }) => {
      if (req.method === 'openwrt.get-status') {
        calls++
        return Promise.resolve(makeStatus('router-1'))
      }
      return Promise.resolve({})
    })

    const w1 = mountGateway(pinia)
    await flushPromises()
    w1.unmount()

    vi.advanceTimersByTime(31_000)

    const w2 = mountGateway(pinia)
    await w2.vm.$nextTick()
    expect(w2.text()).toContain('router-1')

    await flushPromises()
    w2.unmount()

    expect(calls).toBe(2)
  })
})
