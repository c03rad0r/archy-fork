import { verifyEvent, type Event } from 'nostr-tools'

export interface RentalOffer {
  title: string
  eventId: string
  producer: string
  signedEvent: Event
  terms: { nodeDid: string; contentId: string; sha256: string; priceSats: number; viewingSeconds: number; paymentMethods: string[] }
}

/** Reconstruct wire fields to avoid cached verification flags. The native
 * backend independently verifies these bytes and the seller registration. */
export function checkedRentalOffer(input: unknown): RentalOffer {
  const offer = input as RentalOffer
  if (!offer?.signedEvent) throw new Error('A signed native rental offer is required.')
  const wire = offer.signedEvent
  const encoded = JSON.stringify({ id: wire.id, pubkey: wire.pubkey, created_at: wire.created_at,
    kind: wire.kind, tags: wire.tags, content: wire.content, sig: wire.sig })
  if (new TextEncoder().encode(encoded).length > 32768) throw new Error('Invalid rental offer.')
  const event: Event = JSON.parse(encoded)
  if (![34235, 34236].includes(event.kind) || !verifyEvent(event)
    || event.id !== offer.eventId || event.pubkey !== offer.producer
    || !Array.isArray(event.tags) || event.tags.length > 128 || event.tags.some(t => t.length > 16)) throw new Error('Invalid rental signature.')
  const tag = (name: string) => {
    const found = event.tags.filter(t => t[0] === name)
    if (found.length !== 1 || found[0]!.length !== 2) throw new Error('Ambiguous rental terms.')
    return found[0]![1]!
  }
  if (!['archipelago-rental-v1','archipelago-film-v2'].includes(tag('protocol')) || tag('title') !== offer.title
    || !event.tags.some(t => t.length === 2 && t[0] === 't' && t[1] === tag('protocol'))) throw new Error('Rental publication changed.')
  const terms = JSON.parse(tag('rental')) as RentalOffer['terms']
  const fields = ['nodeDid', 'contentId', 'sha256', 'priceSats', 'viewingSeconds', 'paymentMethods'] as const
  if (Object.keys(terms).length !== fields.length || fields.some(k => JSON.stringify(terms[k]) !== JSON.stringify(offer.terms?.[k]))
    || !Array.isArray(terms.paymentMethods) || !terms.paymentMethods.some(m => m === 'cashu' || m === 'lightning' || m === 'onchain')
    || !Number.isSafeInteger(terms.priceSats) || terms.priceSats <= 0) throw new Error('Native rental: Not offered.')
  return { ...structuredClone(offer), signedEvent: event, terms }
}
