import { describe, expect, it } from 'vitest'
import { finalizeEvent } from 'nostr-tools/pure'
import { decode } from 'nostr-tools/nip19'
import { HardwareInventory } from '../hardwareListings'

const key = new Uint8Array(32).fill(1)
const now = 1_790_000_000
const relay = 'wss://relay.invalid'
function signed(overrides: Partial<Parameters<typeof finalizeEvent>[0]> = {}) {
  return finalizeEvent({ kind: 30402, created_at: now, content: 'OpenWrt router',
    tags: [['d', 'router'], ['title', 'OpenWrt router']], ...overrides }, key)
}

describe('verified addressable hardware inventory', () => {
  it('separates LoRa listings from phones, routers and unrelated products', () => {
    const inventory = new HardwareInventory()
    inventory.accept(signed({ content: 'LoRa handheld', tags: [['d', 'radio'], ['title', 'LILYGO T-Deck'], ['t', 'lora']] }), relay, now)
    inventory.accept(signed(), relay, now)
    expect(inventory.listings('lora', now).map(item => item.title)).toEqual(['LILYGO T-Deck'])
    expect(inventory.listings('router', now)).toHaveLength(1)
    expect(inventory.listings('phone', now)).toHaveLength(0)
  })
  it('accepts authentic listings and generates an exact addressable Nostr source link', () => {
    const inventory = new HardwareInventory(), event = signed()
    expect(inventory.accept(event, relay, now)).toBe(true)
    const items = inventory.listings('router', now)
    expect(items).toHaveLength(1)
    expect(decode(items[0]!.sourceUri!.slice(6))).toEqual({ type: 'naddr', data: {
      identifier: 'router', pubkey: event.pubkey, kind: 30402, relays: [relay],
    } })
  })
  it('rejects tampered content, including an inherited verification-cache symbol', () => {
    const inventory = new HardwareInventory(), event = signed()
    expect(inventory.accept({ ...event, content: 'OpenWrt altered offer' }, relay, now)).toBe(false)
    expect(inventory.accept({ ...event, sig: '0'.repeat(128) }, relay, now)).toBe(false)
    expect(inventory.listings('router', now)).toHaveLength(0)
  })
  it('keeps a newer sold tombstone over an older active event, regardless of arrival order', () => {
    const old = signed(), sold = signed({ created_at: now + 1, tags: [['d', 'router'], ['status', 'sold']] })
    for (const events of [[old, sold], [sold, old]]) {
      const inventory = new HardwareInventory()
      events.forEach(event => inventory.accept(event, relay, now + 1))
      expect(inventory.listings('router', now + 1)).toHaveLength(0)
    }
  })
  it('a replacement that no longer matches hardware hides the previous listing', () => {
    const inventory = new HardwareInventory()
    inventory.accept(signed(), relay, now)
    inventory.accept(signed({ content: 'A book', created_at: now + 1, tags: [['d', 'router'], ['title', 'Book']] }), relay, now + 1)
    expect(inventory.listings('router', now + 1)).toHaveLength(0)
  })
  it('uses deterministic lowest-ID tie breaking and separates seller/address identities', () => {
    const a = signed(), b = signed({ content: 'OpenWrt second offer' })
    const inventory = new HardwareInventory()
    inventory.accept(a, relay, now); inventory.accept(b, relay, now)
    expect(inventory.listings('router', now)[0]!.id).toBe([a.id, b.id].sort()[0])
    inventory.accept(signed({ tags: [['d', 'another']] }), relay, now)
    expect(inventory.listings('router', now)).toHaveLength(2)
  })
  it('refuses malformed, future, missing-identifier and oversized inputs', () => {
    const inventory = new HardwareInventory()
    for (const event of [null, {}, signed({ kind: 1 }), signed({ tags: [] }),
      signed({ created_at: now + 301 }), signed({ content: 'x'.repeat(65537) }),
      { ...signed(), tags: [['d', {}]] }]) expect(inventory.accept(event, relay, now)).toBe(false)
  })
  it('hides expired and non-active offers; rejects executable image URLs', () => {
    const inventory = new HardwareInventory()
    inventory.accept(signed({ tags: [['d', 'expired'], ['expiration', String(now)]] }), relay, now)
    inventory.accept(signed({ tags: [['d', 'draft'], ['status', 'draft']] }), relay, now)
    inventory.accept(signed({ tags: [['d', 'unsafe-image'], ['image', 'javascript:alert(1)']] }), relay, now)
    expect(inventory.listings('router', now)).toHaveLength(1)
    expect(inventory.listings('router', now)[0]!.image).toBe('')
  })
  it('does not classify unrelated untitled offers using a generated hardware title', () => {
    const inventory = new HardwareInventory()
    inventory.accept(signed({ content: 'A book', tags: [['d', 'book']] }), relay, now)
    expect(inventory.listings('router', now)).toHaveLength(0)
    expect(inventory.listings('phone', now)).toHaveLength(0)
  })
  it('honors signed author deletion by event ID before or after the offer arrives', () => {
    const offer = signed()
    const deletion = signed({ kind: 5, created_at: now + 1, content: '', tags: [['e', offer.id]] })
    for (const events of [[offer, deletion], [deletion, offer]]) {
      const inventory = new HardwareInventory()
      events.forEach(event => inventory.accept(event, relay, now + 1))
      expect(inventory.listings('router', now + 1)).toHaveLength(0)
    }
  })
  it('foreign signatures cannot delete another seller by event ID or address', () => {
    const inventory = new HardwareInventory(), offer = signed()
    const deletion = finalizeEvent({ kind: 5, created_at: now + 1, content: '',
      tags: [['e', offer.id], ['a', `30402:${offer.pubkey}:router`]] }, new Uint8Array(32).fill(2))
    inventory.accept(offer, relay, now + 1); inventory.accept(deletion, relay, now + 1)
    expect(inventory.listings('router', now + 1)).toHaveLength(1)
  })
  it('address deletion suppresses older versions, not a later newly published version', () => {
    const inventory = new HardwareInventory(), offer = signed()
    inventory.accept(signed({ kind: 5, created_at: now + 1, content: '', tags: [['a', `30402:${offer.pubkey}:router`]] }), relay, now + 2)
    inventory.accept(offer, relay, now + 2)
    expect(inventory.listings('router', now + 2)).toHaveLength(0)
    inventory.accept(signed({ created_at: now + 2 }), relay, now + 2)
    expect(inventory.listings('router', now + 2)).toHaveLength(1)
  })
  it('retains a snapshot after callers mutate their input', () => {
    const inventory = new HardwareInventory(), event = signed()
    inventory.accept(event, relay, now)
    event.tags.push(['status', 'sold'])
    expect(inventory.listings('router', now)).toHaveLength(1)
  })
})
