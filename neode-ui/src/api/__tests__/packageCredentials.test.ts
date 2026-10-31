import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('../rpc-client', () => ({ rpcClient: { call: vi.fn() } }))

import { rpcClient } from '../rpc-client'
import { fetchPackageCredentials } from '../packageCredentials'

describe('package credential authority', () => {
  beforeEach(() => vi.mocked(rpcClient.call).mockReset())

  it('mints a dashboard-only one-time capability before redeeming credentials', async () => {
    vi.mocked(rpcClient.call)
      .mockResolvedValueOnce({ capability: 'unguessable-one-time-capability' })
      .mockResolvedValueOnce({ credentials: [{ label: 'Password', value: 'secret' }] })

    await expect(fetchPackageCredentials('datum')).resolves.toEqual({
      credentials: [{ label: 'Password', value: 'secret' }],
    })
    expect(rpcClient.call).toHaveBeenNthCalledWith(1, expect.objectContaining({
      method: 'package.credentials-authorize',
      params: { app_id: 'datum' },
      dedup: false,
    }))
    expect(rpcClient.call).toHaveBeenNthCalledWith(2, expect.objectContaining({
      method: 'package.credentials',
      params: { app_id: 'datum', capability: 'unguessable-one-time-capability' },
      dedup: false,
    }))
  })

  it('fails closed without attempting redemption when capability minting is malformed', async () => {
    vi.mocked(rpcClient.call).mockResolvedValueOnce({ capability: '' })
    await expect(fetchPackageCredentials('datum')).rejects.toThrow('Credential capability unavailable')
    expect(rpcClient.call).toHaveBeenCalledTimes(1)
  })
})
