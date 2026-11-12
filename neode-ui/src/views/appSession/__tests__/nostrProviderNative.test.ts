import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { afterEach, expect, it, vi } from 'vitest'

const source = readFileSync(resolve(process.cwd(), 'public/nostr-provider.js'), 'utf8')
type NativeSigner = { postMessage: ReturnType<typeof vi.fn>; onmessage?: (event: { data: string }) => void }
const appWindow = window as Window & {
  ArchipelagoSigner?: NativeSigner
  __archipelagoNostr?: boolean
  nostr?: { getRelays: () => Promise<unknown> }
}

afterEach(() => {
  delete appWindow.ArchipelagoSigner
  delete appWindow.__archipelagoNostr
  delete appWindow.nostr
  document.querySelector('#archipelago-nostr-signer')?.remove()
  vi.restoreAllMocks()
})

it('uses the scoped native transport without creating an iframe and retains canonical responses', async () => {
  const transport: NativeSigner = { postMessage: vi.fn() }
  appWindow.ArchipelagoSigner = transport
  window.eval(source)
  expect(document.querySelector('#archipelago-nostr-signer')).toBeNull()
  const result = appWindow.nostr!.getRelays()
  expect(transport.postMessage).toHaveBeenCalledTimes(1)
  const request = JSON.parse(transport.postMessage.mock.calls[0]![0])
  expect(request).toMatchObject({ type: 'nostr-request', method: 'getRelays' })
  transport.onmessage?.({ data: JSON.stringify({ type: 'nostr-response', id: request.id, result: { relay: {} } }) })
  await expect(result).resolves.toEqual({ relay: {} })
  expect(document.querySelector('#archipelago-nostr-signer')).toBeNull()
})
