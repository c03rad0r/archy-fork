import { defineStore } from 'pinia'

// Blobs, not object URLs: each mounted view owns and revokes its own URLs.
// Never persisted; logout drops the cache with the other session state.
export const usePeerPreviewsStore = defineStore('peerPreviews', () => {
  const entries = new Map<string, { blob: Blob; expires: number }>()
  let bytes = 0
  let generation = 0
  const maxBytes = 16 * 1024 * 1024
  function remove(key: string) {
    const entry = entries.get(key)
    if (entry) bytes -= entry.blob.size
    entries.delete(key)
  }
  function get(key: string): Blob | undefined {
    const entry = entries.get(key)
    if (!entry) return
    if (Date.now() >= entry.expires) { remove(key); return }
    entries.delete(key)
    entries.set(key, entry)
    return entry.blob
  }
  function put(key: string, blob: Blob) {
    remove(key)
    if (blob.size > maxBytes) return
    while (entries.size && (bytes + blob.size > maxBytes || entries.size >= 64)) {
      remove(entries.keys().next().value!)
    }
    entries.set(key, { blob, expires: Date.now() + 30_000 })
    bytes += blob.size
  }
  function reset() { entries.clear(); bytes = 0; generation++ }
  const currentGeneration = () => generation
  return { get, put, reset, currentGeneration }
})
