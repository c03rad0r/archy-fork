import { verifyEvent, type Event } from 'nostr-tools/pure'
import { naddrEncode } from 'nostr-tools/nip19'

export interface HardwareListing {
  id: string
  pubkey: string
  title: string
  summary: string
  content: string
  location: string
  status: string
  image: string
  price?: { amount: string; currency: string; frequency?: string }
  relay: string
  sourceUri?: string
  signatureVerified?: boolean
}

// NIP19 TLV lengths occupy one byte. Its UTF-8 decoder must also recover
// the exact string: no surrogate replacement, BOM loss, trimming or truncation.
function encodableSourceField(value: string): boolean {
  const bytes = new TextEncoder().encode(value)
  return bytes.length <= 255 && new TextDecoder('utf-8').decode(bytes) === value
}
function sourceUri(identifier: string, pubkey: string, relay: string): string | undefined {
  try {
    if (!encodableSourceField(identifier)) return undefined
    const relays = encodableSourceField(relay) ? [relay] : []
    return `nostr:${naddrEncode({ identifier, pubkey, kind: 30402, relays })}`
  } catch {
    // Link availability must not change signed inventory or abort discovery.
    return undefined
  }
}

function tag(event: Event, name: string): string {
  return event.tags.find(item => item[0] === name)?.[1]?.trim() ?? ''
}
function imageUrl(value: string): string {
  try {
    const url = new URL(value)
    return ['https:', 'http:'].includes(url.protocol) && !url.username && !url.password ? url.href : ''
  } catch { return '' }
}

/** One bounded search, including tombstones, shared across its configured relays. */
export class HardwareInventory {
  private readonly allowedAuthors?: ReadonlySet<string>
  constructor(allowedAuthors?: ReadonlySet<string>) { this.allowedAuthors = allowedAuthors }
  private latest = new Map<string, { event: Event; relay: string }>()
  private deletedIds = new Set<string>()
  private deletedAddresses = new Map<string, number>()

  accept(input: unknown, relay: string, now = Math.floor(Date.now() / 1000)): boolean {
    if (!input || typeof input !== 'object') return false
    let event = input as Event
    // Bound all expensive verification and rendering before doing cryptography.
    if (![30402, 5].includes(event.kind) || typeof event.id !== 'string' || !/^[a-f0-9]{64}$/.test(event.id)
      || typeof event.pubkey !== 'string' || !/^[a-f0-9]{64}$/.test(event.pubkey)
      || (this.allowedAuthors !== undefined && !this.allowedAuthors.has(event.pubkey))
      || typeof event.sig !== 'string' || !/^[a-f0-9]{128}$/.test(event.sig)
      || typeof event.content !== 'string' || event.content.length > 65536
      || !Number.isSafeInteger(event.created_at) || event.created_at < 0 || event.created_at > now + 300
      || !Array.isArray(event.tags) || event.tags.length > 128
      || !event.tags.every(row => Array.isArray(row) && row.length <= 16
        && row.every(value => typeof value === 'string' && value.length <= 4096))) return false
    const identifier = event.tags.find(row => row[0] === 'd')?.[1]
    if (event.kind === 30402 && (typeof identifier !== 'string' || !identifier.length || identifier.length > 256)) return false
    // Do not inherit nostr-tools' verification-cache symbol from a caller or
    // retain mutable caller-owned tags after validating the signature.
    event = { id: event.id, pubkey: event.pubkey, sig: event.sig, kind: event.kind,
      created_at: event.created_at, content: event.content, tags: event.tags.map(row => [...row]) }
    try { if (!verifyEvent(event)) return false } catch { return false }
    if (event.kind === 5) {
      let accepted = false
      for (const row of event.tags) {
        if (row[0] === 'e' && /^[a-f0-9]{64}$/.test(row[1] ?? '') && this.deletedIds.size < 1000) {
          // A deletion is meaningful only for this signing author's events.
          this.deletedIds.add(`${event.pubkey}:${row[1]}`)
          accepted = true
        }
        const prefix = `30402:${event.pubkey}:`
        if (row[0] === 'a' && row[1]?.startsWith(prefix)) {
          const id = row[1].slice(prefix.length)
          if (!id || id.length > 256) continue
          const address = `${event.pubkey}:${id}`
          const previous = this.deletedAddresses.get(address)
          if (previous === undefined && this.deletedAddresses.size >= 1000) continue
          this.deletedAddresses.set(address, Math.max(previous ?? 0, event.created_at))
          accepted = true
        }
      }
      return accepted
    }
    const address = `${event.pubkey}:${identifier}`
    const previous = this.latest.get(address)?.event
    // NIP-01: latest timestamp wins; equal timestamps use the lowest event ID.
    if (previous && (previous.created_at > event.created_at
      || (previous.created_at === event.created_at && previous.id <= event.id))) return false
    if (!previous && this.latest.size >= 1000) return false
    this.latest.set(address, { event, relay })
    return true
  }

  listings(kind: 'router' | 'phone' | 'lora', now = Math.floor(Date.now() / 1000)): HardwareListing[] {
    const result: HardwareListing[] = []
    for (const [address, { event, relay }] of this.latest) {
      if (this.deletedIds.has(`${event.pubkey}:${event.id}`)
        || (this.deletedAddresses.get(address) ?? -1) >= event.created_at) continue
      const status = tag(event, 'status') || 'active'
      const expiration = tag(event, 'expiration')
      if (status !== 'active' || (expiration && (!/^\d+$/.test(expiration)
        || !Number.isSafeInteger(Number(expiration)) || Number(expiration) <= now))) continue
      const title = tag(event, 'title') || (kind === 'phone' ? 'Pixel phone' : kind === 'lora' ? 'LoRa device' : 'OpenWrt router')
      const summary = tag(event, 'summary') || event.content.split('\n')[0]?.slice(0, 150) || 'Hardware listing'
      // Search seller-provided metadata, never our generated fallback title.
      const searchable = `${tag(event, 'title')} ${tag(event, 'summary')} ${event.content} ${event.tags.flat().join(' ')}`
      if (!(kind === 'phone' ? /\bpixel\b/i : kind === 'lora' ? /\blora\b|meshcore|meshtastic|t[- ]?deck|t[- ]?echo|rak4631|heltec/i : /openwrt|gl[- .]?inet|beryl|flint|nanopi|gl-mt3000|gl-mt6000/i).test(searchable)) continue
      const price = event.tags.find(row => row[0] === 'price')
      const identifier = event.tags.find(row => row[0] === 'd')![1]!
      result.push({ id: event.id, pubkey: event.pubkey, title, summary, content: event.content,
        location: tag(event, 'location'), status, image: imageUrl(tag(event, 'image')), relay,
        price: price?.[1] && price[2] ? { amount: price[1], currency: price[2], frequency: price[3] } : undefined,
        signatureVerified: true,
        sourceUri: sourceUri(identifier, event.pubkey, relay),
      })
    }
    return result.sort((a, b) => a.id.localeCompare(b.id))
  }
}
