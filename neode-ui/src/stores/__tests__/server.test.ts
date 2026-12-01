import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, disposePinia, getActivePinia, setActivePinia } from 'pinia'
import { reactive, nextTick } from 'vue'

const fake = reactive<{ packages: Record<string, any>; data: { notifications: any[] } | null }>({ packages: {}, data: null })
vi.mock('../sync', () => ({ useSyncStore: () => fake }))
vi.mock('../../api/rpc-client', () => ({ rpcClient: {} }))
const discovery = vi.hoisted(() => vi.fn(async () => {}))
vi.mock('../cloudSources', () => ({ useCloudSourcesStore: () => ({ refresh: discovery }) }))
import { useServerStore } from '../server'

afterEach(() => { const pinia = getActivePinia(); if (pinia) disposePinia(pinia) })

function installing(phase = 'preparing-app') {
  return { state: 'installing', manifest: { title: 'Git Workshop' }, 'install-progress': { phase, size: 0, downloaded: 0 } }
}

describe('installation state after hard refresh', () => {
  beforeEach(() => {
    discovery.mockClear()
    setActivePinia(createPinia())
    fake.packages = {}
    fake.data = null
  })

  it('restores an in-flight install from an already-loaded server snapshot', () => {
    fake.packages = { 'archipelago-source': installing() }
    const store = useServerStore()
    expect(store.isInstalling('archipelago-source')).toBe(true)
    expect(store.installingApps.get('archipelago-source')).toMatchObject({
      progress: null,
      status: 'installing',
      message: 'Preparing app…',
    })
  })

  it('keeps a long download visible and clears it on terminal success', async () => {
    const store = useServerStore()
    fake.packages = { 'nginx-proxy-manager': installing() }
    await nextTick()
    expect(store.isInstalling('nginx-proxy-manager')).toBe(true)
    fake.packages = { 'nginx-proxy-manager': installing() }
    await nextTick()
    expect(store.installingApps.get('nginx-proxy-manager')?.progress).toBeNull()
    fake.packages = { 'nginx-proxy-manager': { state: 'running' } }
    await nextTick()
    expect(store.isInstalling('nginx-proxy-manager')).toBe(false)
  })

  it('clears an observed install removed by a fresh snapshot without a notification', async () => {
    fake.packages = { searxng: installing() }
    const store = useServerStore()
    fake.packages = {}
    await nextTick()
    expect(store.isInstalling('searxng')).toBe(false)
  })

  it('shows the local build phase across a refresh', () => {
    fake.packages = { 'archipelago-source': installing('building-image') }
    expect(useServerStore().installingApps.get('archipelago-source')).toMatchObject({
      progress: null, message: 'Building app image on this node…',
    })
  })

  it('surfaces an asynchronous backend install failure and permits retry', async () => {
    const store = useServerStore()
    store.setInstallProgress('searxng', { id: 'searxng', title: 'SearXNG', message: 'Queued…' })
    fake.data = { notifications: [{
      id: 'install-failed-searxng',
      level: 'error',
      title: 'Could not install searxng',
      message: 'The node runtime cannot enforce AppArmor.',
      timestamp: new Date().toISOString(),
      app_id: 'searxng',
    }] }
    await nextTick()
    expect(store.installingApps.get('searxng')).toMatchObject({
      status: 'error',
      message: 'The node runtime cannot enforce AppArmor.',
    })
    expect(store.isInstalling('searxng')).toBe(false)
    fake.packages = { filebrowser: { state: 'running' } }
    await nextTick()
    expect(store.installingApps.get('searxng')?.status).toBe('error')
    store.clearInstallProgress('searxng')
  })
})

it('connects a supported file app when installation becomes ready without repeated discovery on progress updates', async () => {
  setActivePinia(createPinia()); fake.packages = {}; discovery.mockClear()
  useServerStore()
  fake.packages = { nextcloud: installing() }; await nextTick()
  expect(discovery).not.toHaveBeenCalled()
  fake.packages = { nextcloud: { state: 'running' } }; await nextTick()
  expect(discovery).toHaveBeenCalledTimes(1)
  fake.packages = { nextcloud: { state: 'running', health: 'healthy' } }; await nextTick()
  expect(discovery).toHaveBeenCalledTimes(1)
  fake.packages = { nextcloud: { state: 'running' }, immich: { state: 'running' } }; await nextTick()
  expect(discovery).toHaveBeenCalledTimes(2)
})
