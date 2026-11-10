import { describe, expect, it } from 'vitest'
import { finalizeEvent } from 'nostr-tools'
import { checkedRentalOffer } from '../signedRentalOffer'

function fixture(methods = ['cashu']) {
  const terms = {nodeDid:'did:key:fixture',contentId:'registered_fixture',sha256:'a'.repeat(64),priceSats:8,viewingSeconds:3600,paymentMethods:methods}
  const signedEvent = finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','project'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(terms)]]},new Uint8Array(32).fill(7))
  return {title:'Film',terms,signedEvent,eventId:signedEvent.id,producer:signedEvent.pubkey}
}
describe('signed native checkout selection', () => {
  it('retains the exact wire proof independently of the application object', () => {
    const offer = fixture(), saved = checkedRentalOffer(offer)
    expect(saved).toEqual(offer)
    offer.signedEvent.tags[0]![1] = 'changed'
    expect(saved.signedEvent.tags[0]![1]).toBe('project')
    expect(() => checkedRentalOffer(offer)).toThrow()
  })
  it.each(['nodeDid','contentId','sha256','priceSats','viewingSeconds','paymentMethods'])('rejects substituted %s', field => {
    const offer = fixture()
    ;(offer.terms as Record<string, unknown>)[field] = field === 'priceSats' ? 9 : field === 'viewingSeconds' ? 3601 : field === 'paymentMethods' ? ['lightning'] : 'foreign'
    expect(() => checkedRentalOffer(offer)).toThrow()
  })
  it.each(['eventId','producer','title'])('rejects changed %s', field => {
    const offer = fixture()
    ;(offer as Record<string,unknown>)[field] = 'foreign'
    expect(() => checkedRentalOffer(offer)).toThrow()
  })
  it('preserves a signed Lightning-only offer and rejects unsupported or unsigned projections', () => {
    expect(checkedRentalOffer(fixture(['lightning'])).terms.paymentMethods).toEqual(['lightning'])
    expect(() => checkedRentalOffer(fixture(['fedimint']))).toThrow('Not offered')
    expect(() => checkedRentalOffer({...fixture(),signedEvent:undefined})).toThrow('signed')
  })
  it('accepts a signed zero-price offer while rejecting a negative price', () => {
    const free = fixture()
    free.terms.priceSats = 0
    free.signedEvent = finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','project'],['title','Film'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(free.terms)]]},new Uint8Array(32).fill(7))
    free.eventId = free.signedEvent.id
    expect(checkedRentalOffer(free).terms.priceSats).toBe(0)
    free.terms.priceSats = -1
    expect(() => checkedRentalOffer(free)).toThrow()
  })
})
