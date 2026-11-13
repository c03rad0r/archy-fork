import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, disposePinia, getActivePinia, setActivePinia } from 'pinia'
import { reactive, nextTick } from 'vue'

const fake = reactive<{ packages: Record<string, unknown> }>({ packages: {} })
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
  })

  it('restores an in-flight install from an already-loaded server snapshot', () => {
    fake.packages = { 'archipelago-source': installing() }
    const store = useServerStore()
    expect(store.isInstalling('archipelago-source')).toBe(true)
    expect(store.installingApps.get('archipelago-source')).toMatchObject({
      progress: 20,
      message: 'Downloading, building and starting app…',
    })
  })

  it('keeps a long download visible and clears it on terminal success', async () => {
    const store = useServerStore()
    fake.packages = { 'nginx-proxy-manager': installing() }
    await nextTick()
    expect(store.isInstalling('nginx-proxy-manager')).toBe(true)
    fake.packages = { 'nginx-proxy-manager': installing() }
    await nextTick()
    expect(store.installingApps.get('nginx-proxy-manager')?.progress).toBe(20)
    fake.packages = { 'nginx-proxy-manager': { state: 'running' } }
    await nextTick()
    expect(store.isInstalling('nginx-proxy-manager')).toBe(false)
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
