import { afterEach, expect, it, vi } from 'vitest'

afterEach(() => { vi.unstubAllGlobals(); localStorage.clear(); sessionStorage.clear() })

it.each(['unavailable', 'unauthorized', 'html-fallback'])('keeps a %s catalog failure retryable instead of caching an empty store', async (failure) => {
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
    if (url === '/api/app-catalog' && failure === 'html-fallback') return {
      ok: true, status: 200, json: async () => { throw new SyntaxError('Unexpected token < in HTML dashboard fallback') },
    }
    return { ok: false, status: failure === 'unauthorized' ? 401 : 503 }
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
