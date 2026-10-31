// Browser-local example only. Not shared node storage, a wallet or a secret store.
export const STORAGE_KEY = 'archipelago-app-starter:items:v1'
const MAX_ITEMS = 1000
const MAX_SERIALIZED_LENGTH = 1024 * 1024
export function readItems(storage) {
  const raw = storage.getItem(STORAGE_KEY)
  if (raw === null) return []
  if (raw.length > MAX_SERIALIZED_LENGTH) throw new Error('Saved items exceed the supported size')
  const value = JSON.parse(raw)
  if (!Array.isArray(value) || value.length > MAX_ITEMS) throw new Error('Invalid saved items')
  const ids = new Set()
  for (const item of value) {
    if (!item || typeof item !== 'object' || !Number.isSafeInteger(item.id) || item.id < 1 ||
        typeof item.name !== 'string' || !item.name.length || item.name.length > 200 ||
        typeof item.detail !== 'string' || item.detail.length > 500 || ids.has(item.id) ||
        Object.keys(item).some(key => !['id', 'name', 'detail'].includes(key))) {
      throw new Error('Invalid saved item')
    }
    ids.add(item.id)
  }
  return value.map(({ id, name, detail }) => ({ id, name, detail }))
}
export function addItem(storage) {
  // Read before writing: never silently replace unreadable or invalid saved data.
  const items = readItems(storage)
  if (items.length >= MAX_ITEMS) throw new Error('This example supports up to 1000 items')
  const nextId = items.reduce((max, item) => Math.max(max, item.id), 0) + 1
  if (!Number.isSafeInteger(nextId)) throw new Error('Item IDs exhausted')
  const next = [...items, { id: nextId, name: `Item ${nextId}`, detail: 'Saved in this browser only.' }]
  const serialized = JSON.stringify(next)
  if (serialized.length > MAX_SERIALIZED_LENGTH) throw new Error('New item would exceed the supported size')
  storage.setItem(STORAGE_KEY, serialized)
  return next
}
