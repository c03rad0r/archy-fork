import { decryptFromString } from './crypto'

/** Authenticate existing ciphertext before accepting an unlock. Never rewrites
 * records while checking a candidate, including on wrong password/corruption. */
export async function verifyStoredKey(key: CryptoKey): Promise<void> {
  for (const [name, store] of [['aiui-store', 'conversations'], ['aiui-vault', 'api-keys']]) {
    const records = await new Promise<Record<string, unknown>[]>((resolve, reject) => {
      const open = indexedDB.open(name!)
      let absent = false
      open.onupgradeneeded = () => { absent = true; open.transaction?.abort() }
      open.onerror = () => absent ? resolve([]) : reject(open.error)
      open.onsuccess = () => {
        const db = open.result
        if (!db.objectStoreNames.contains(store!)) { db.close(); resolve([]); return }
        const request = db.transaction(store!, 'readonly').objectStore(store!).getAll()
        request.onsuccess = () => { db.close(); resolve(request.result) }
        request.onerror = () => { db.close(); reject(request.error) }
      }
    })
    for (const record of records) {
      const ciphertext = typeof record.encrypted === 'string' ? record.encrypted
        : record.encrypted === true && typeof record.value === 'string' ? record.value : null
      if (ciphertext) await decryptFromString(ciphertext, key)
    }
  }
}
