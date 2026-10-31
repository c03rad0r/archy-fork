import { afterEach, describe, expect, it, vi } from 'vitest'
import { finalizeEvent } from 'nostr-tools/pure'
import { decode, naddrEncode } from 'nostr-tools/nip19'
import { HardwareInventory } from '../hardwareListings'

vi.mock('nostr-tools/nip19', async importOriginal => {
  const actual = await importOriginal<typeof import('nostr-tools/nip19')>()
  return { ...actual, naddrEncode: vi.fn(actual.naddrEncode) }
})
afterEach(() => vi.mocked(naddrEncode).mockClear())
const now = 1790000000
const relay = 'wss://relay.invalid'
const key = new Uint8Array(32).fill(7)
function offer(identifier: string, created_at = now, extra: string[][] = []) {
  return finalizeEvent({ kind: 30402, created_at, content: 'OpenWrt router', tags: [['d', identifier], ...extra] }, key)
}
function listed(identifier: string, hint = relay) {
  const event = offer(identifier)
  const before = JSON.stringify(event)
  const inventory = new HardwareInventory()
  expect(inventory.accept(event, hint, now)).toBe(true)
  const items = inventory.listings('router', now)
  expect(items).toHaveLength(1)
  expect(items[0]!.id).toBe(event.id)
  expect(JSON.stringify(event)).toBe(before)
  return items[0]!
}
function exact(identifier: string, hint = relay, expectedRelays = [hint]) {
  const item = listed(identifier, hint)
  expect(decode(item.sourceUri!.slice(6))).toEqual({ type: 'naddr', data: {
    identifier, pubkey: item.pubkey, kind: 30402, relays: expectedRelays,
  } })
}
describe('signed source-link exact UTF-8 boundaries', () => {
  it.each(['a'.repeat(255), 'é'.repeat(127) + 'a', '😀'.repeat(63) + 'abc', ' spaced ', 'é', 'e\u0301'])('roundtrips representable identity exactly %#', identifier => exact(identifier))
  it.each(['a'.repeat(256), 'é'.repeat(128), '😀'.repeat(64), '\ud800', '\udfff', '\ufeffrouter'])('retains signed listing with unavailable link, not changed identity %#', identifier => {
    expect(listed(identifier)!.sourceUri).toBeUndefined()
    expect(naddrEncode).not.toHaveBeenCalled()
  })
  it.each(['wss://' + 'a'.repeat(249), 'wss://' + 'é'.repeat(124) + 'a'])('retains exact 255-byte relay hint %#', hint => exact('router', hint))
  it.each(['wss://' + 'a'.repeat(250), 'wss://' + 'é'.repeat(125), 'wss://\ud800'])('omits unencodable optional relay, not listing identity %#', hint => exact('router', hint, []))
  it('isolates encoder exceptions without dropping another offer or leaving search unresolved', () => {
    const inventory = new HardwareInventory()
    const first = offer('first'), second = offer('second')
    inventory.accept(first, relay, now); inventory.accept(second, relay, now)
    vi.mocked(naddrEncode).mockImplementationOnce(() => { throw new Error('injected encoder failure') })
    const items = inventory.listings('router', now)
    expect(items).toHaveLength(2)
    expect(items.find(item => item.id === first.id)?.sourceUri).toBeUndefined()
    expect(decode(items.find(item => item.id === second.id)!.sourceUri!.slice(6)).type).toBe('naddr')
  })
  it('keeps replacement and author withdrawal semantics for unencodable identities', () => {
    const identifier = 'é'.repeat(128)
    const inventory = new HardwareInventory()
    inventory.accept(offer(identifier, now - 2), relay, now)
    inventory.accept(offer(identifier, now - 1, [['status', 'inactive']]), relay, now)
    expect(inventory.listings('router', now)).toEqual([])
    inventory.accept(offer(identifier), relay, now)
    expect(inventory.listings('router', now)).toHaveLength(1)
    const pubkey = offer(identifier).pubkey
    const deletion = finalizeEvent({ kind: 5, created_at: now, content: '', tags: [['a', `30402:${pubkey}:${identifier}`]] }, key)
    expect(inventory.accept(deletion, relay, now)).toBe(true)
    expect(inventory.listings('router', now)).toEqual([])
  })
})
