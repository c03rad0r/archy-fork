/** Explicitly scoped deletion; AIUI shares an origin with the dashboard. */
export async function wipeAIUIData(includeKeys: boolean): Promise<void> {
  const keys = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i))
  for (const key of keys) {
    if (!key?.startsWith('aiui-')) continue
    if (!includeKeys && (key === 'aiui-crypto-salt' || key.includes('api-key') || key.includes('vault'))) continue
    localStorage.removeItem(key)
  }
  const databases = ['aiui-store', 'aiui-favorites', 'aiui-nostr-dms']
  if (includeKeys) databases.push('aiui-vault')
  await Promise.all(databases.map(name => new Promise<void>((resolve, reject) => {
    const request = indexedDB.deleteDatabase(name)
    request.onsuccess = () => resolve()
    request.onerror = () => reject(request.error)
    request.onblocked = () => reject(new Error(`Close other AIUI tabs before deleting ${name}`))
  })))
}
