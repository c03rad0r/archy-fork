import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { usePeerPreviewsStore } from '../peerPreviews'

describe('session thumbnail cache', () => {
  beforeEach(() => { setActivePinia(createPinia()); vi.useFakeTimers() })
  afterEach(() => vi.useRealTimers())
  it('reuses recent bytes but expires them without extending age on reads', () => {
    const store = usePeerPreviewsStore(), blob = new Blob(['preview'])
    store.put('peer:file', blob)
    vi.advanceTimersByTime(20_000)
    expect(store.get('peer:file')).toBe(blob)
    vi.advanceTimersByTime(10_000)
    expect(store.get('peer:file')).toBeUndefined()
  })
  it('evicts least recently used bytes before exceeding its memory budget', () => {
    const store = usePeerPreviewsStore(), blob = new Blob([new Uint8Array(6 * 1024 * 1024)])
    store.put('one', blob); store.put('two', blob)
    store.get('one')
    store.put('three', blob)
    expect(store.get('one')).toBe(blob)
    expect(store.get('two')).toBeUndefined()
    expect(store.get('three')).toBe(blob)
  })
  it('clears bytes and invalidates in-flight generations on logout', () => {
    const store = usePeerPreviewsStore()
    const generation = store.currentGeneration()
    store.put('peer:file', new Blob(['preview']))
    store.reset()
    expect(store.get('peer:file')).toBeUndefined()
    expect(store.currentGeneration()).not.toBe(generation)
    expect(sessionStorage.getItem('peer:file')).toBeNull()
  })
})
