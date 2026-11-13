import { describe, expect, it, vi } from 'vitest'
import { useOwnedSharePrices } from '../useOwnedSharePrices'
import { rpcClient } from '@/api/rpc-client'
import type { FileBrowserItem } from '@/api/filebrowser-client'

vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
const file = (path: string): FileBrowserItem => ({ name: path.split('/').pop()!, path, extension: 'jpg', type: 'image/jpeg', isDir: false, size: 42, modified: '' })

describe('owner Cloud share price', () => {
  it('shows only the owner catalog’s exact priced file path and never treats it as a buyer entitlement', async () => {
    vi.mocked(rpcClient.call).mockResolvedValue({ items: [
      { filename: 'Photos/paid.jpg', access: { paid: { price_sats: 600 } } },
      { filename: 'Photos/free.jpg', access: 'free' },
    ] } as never)
    const shares = useOwnedSharePrices()
    await shares.refresh()
    expect(shares.priceFor(file('/Photos/paid.jpg'))).toBe(600)
    expect(shares.priceFor(file('/Other/paid.jpg'))).toBeUndefined()
    expect(shares.priceFor(file('/Photos/free.jpg'))).toBeUndefined()
  })
  it('suppresses conflicting duplicate terms and clears stale prices if the owner catalog is unavailable', async () => {
    vi.mocked(rpcClient.call).mockResolvedValueOnce({ items: [
      { filename: 'Photos/paid.jpg', access: { paid: { price_sats: 600 } } },
      { filename: 'Photos/paid.jpg', access: { paid: { price_sats: 700 } } },
    ] } as never).mockRejectedValueOnce(new Error('catalog unavailable'))
    const shares = useOwnedSharePrices()
    await shares.refresh()
    expect(shares.priceFor(file('/Photos/paid.jpg'))).toBeUndefined()
    await shares.refresh()
    expect(shares.priceFor(file('/Photos/paid.jpg'))).toBeUndefined()
  })
})
