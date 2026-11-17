import { afterEach, expect, it, vi } from 'vitest'

afterEach(() => { vi.unstubAllGlobals(); localStorage.clear(); sessionStorage.clear() })

it('keeps a transient catalog failure retryable instead of caching an empty store', async () => {
  vi.resetModules()
  const { createPinia, setActivePinia } = await import('pinia')
  setActivePinia(createPinia())
  const { useResourcesStore } = await import('@/stores/resources')
  const { fetchStoreApps } = await import('../curatedApps')
  let available = false
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    if (url === '/api/app-catalog' && available) return {
      ok: true, json: async () => ({ apps: { 'bitcoin-core': {
        version: '28.4.0', manifest: { app: { id: 'bitcoin-core', name: 'Bitcoin Core' } },
      } } }),
    }
    return { ok: false, status: 503 }
  }))
  const store = useResourcesStore()
  const key = 'authenticated-app-catalog'
  await store.refresh(key, fetchStoreApps, { persist: false })
  expect(store.entry(key, false).data).toBeNull()
  expect(store.entry(key, false).fetchedAt).toBeNull()
  expect(store.entry(key, false).error).toContain('temporarily unavailable')
  available = true
  await store.refresh(key, fetchStoreApps, { persist: false })
  expect(store.entry(key, false).error).toBeNull()
  expect(store.entry(key, false).data).toEqual(expect.arrayContaining([
    expect.objectContaining({ id: 'bitcoin-core' }),
  ]))
  expect(store.entry(key, false).fetchedAt).not.toBeNull()
})
