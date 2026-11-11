import { ref } from 'vue'
import { rpcClient } from '@/api/rpc-client'
import { sourceSharePath } from '@/api/source-files'
import type { FileBrowserItem } from '@/api/filebrowser-client'

type Mine = { filename: string; access: string | { paid?: { price_sats?: number } } }
const normalize = (value: string) => value.replace(/^\/+/, '')
export function ownedSharePath(item: FileBrowserItem): string {
  return item.source ? sourceSharePath(item.source) : normalize(item.path)
}

export function useOwnedSharePrices() {
  const prices = ref<Record<string, number>>({})
  async function refresh() {
    try {
      const result = await rpcClient.call<{ items: Mine[] }>({ method: 'content.list-mine' })
      const next: Record<string, number> = {}
      const ambiguous = new Set<string>()
      const seen = new Set<string>()
      for (const item of result.items || []) {
        if (typeof item.filename !== 'string' || !item.filename) continue
        const key = normalize(item.filename)
        if (seen.has(key)) ambiguous.add(key)
        seen.add(key)
        if (typeof item.access !== 'object') continue
        const price = item.access.paid?.price_sats
        if (!Number.isSafeInteger(price) || !price || price < 1) continue
        next[key] = price
      }
      for (const key of ambiguous) delete next[key]
      prices.value = next
    } catch { prices.value = {} }
  }
  function priceFor(item: FileBrowserItem): number | undefined {
    return item.isDir ? undefined : prices.value[ownedSharePath(item)]
  }
  return { priceFor, refresh }
}
