import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('../rpc-client', () => ({ rpcClient: { call: vi.fn() } }))

import { rpcClient } from '../rpc-client'
import { NoPairingRelayError, signerApi } from '../signer-login'

const call = vi.mocked(rpcClient.call)
const relay = (url: string, connected = true, enabled = true) => ({ url, connected, enabled, added_at: 'x' })

describe('signerApi.linkNostrconnectStart', () => {
  beforeEach(() => call.mockReset())

  it('pairs over the enabled wss:// relays, connected ones first', async () => {
    call.mockResolvedValueOnce({
      relays: [
        relay('wss://down.example', false),
        relay('ws://localhost:7777'),
        relay('wss://off.example', true, false),
        relay('wss://up.example'),
      ],
    })
    call.mockResolvedValueOnce({ pairing_id: 'p1', uri: 'nostrconnect://x' })

    await expect(signerApi.linkNostrconnectStart('Phone')).resolves.toEqual({ pairing_id: 'p1', uri: 'nostrconnect://x' })
    expect(call).toHaveBeenLastCalledWith(expect.objectContaining({
      method: 'identity.link-nostrconnect-start',
      params: { name: 'Phone', relays: ['wss://up.example', 'wss://down.example'] },
      maxRetries: 1,
    }))
  })

  it('sends at most three relays, connected ones first', async () => {
    call.mockResolvedValueOnce({ relays: [
      relay('wss://a.example', false), relay('wss://b.example', false),
      relay('wss://c.example'), relay('wss://d.example'), relay('wss://e.example', false),
    ] })
    call.mockResolvedValueOnce({ pairing_id: 'p1', uri: 'nostrconnect://x' })
    await signerApi.linkNostrconnectStart('Phone')
    const params = call.mock.calls[1]![0].params as { relays: string[] }
    expect(params.relays).toEqual(['wss://c.example', 'wss://d.example', 'wss://a.example'])
  })

  it('refuses to start without a relay a signer could reach', async () => {
    call.mockResolvedValueOnce({ relays: [relay('ws://localhost:7777')] })
    await expect(signerApi.linkNostrconnectStart('Phone')).rejects.toBeInstanceOf(NoPairingRelayError)
    expect(call).toHaveBeenCalledTimes(1)
  })
})

describe('signerApi.linkNostrconnectFinish', () => {
  it('polls the pairing with room for the node\'s ten second wait', async () => {
    call.mockResolvedValueOnce({ status: 'pending' })
    const signal = new AbortController().signal
    await signerApi.linkNostrconnectFinish('p1', signal)
    expect(call).toHaveBeenLastCalledWith({
      method: 'identity.link-nostrconnect-finish', params: { pairing_id: 'p1' }, timeout: 20000, maxRetries: 1, signal,
    })
  })
})
