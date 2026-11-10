import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { finalizeEvent, generateSecretKey } from 'nostr-tools'
import { rpcClient } from '@/api/rpc-client'
import { publicDestination, publishFeedback, validateReviewedFeedback, sendFeedbackEvent, type FeedbackDraft } from '../betaFeedback'

vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('../nsitePublishing', () => ({ nsiteIdentities: vi.fn() }))
const keys = generateSecretKey()
const event = finalizeEvent({ kind: 1621, created_at: 123, tags: [['t', 'feedback from beta']], content: 'reviewed report' }, keys)
const identity = { id: 'persona', name: 'Public profile', nostr_pubkey: event.pubkey, is_node: false }
function draft(signed = true): FeedbackDraft {
  return { id: 'report', author_pubkey: event.pubkey, description: { subject: 'App failure', description: 'failed', reproduction: 'open', expected: 'ready', actual: 'stopped' }, diagnostics: {}, diagnostic_sections: [], preview: event, review_digest: 'reviewed-digest', signed_event: signed ? event : null, destination: { relays: ['wss://relay.example.org'], server: null, repository_event: 'announcement', server_list_event: null }, attachments: [], attempts: [] }
}
class RelaySocket {
  static sent: string[] = []
  onopen?: () => void
  onmessage?: (message: { data: string }) => void
  onerror?: () => void
  onclose?: () => void
  constructor() { queueMicrotask(() => this.onopen?.()) }
  send(data: string) { RelaySocket.sent.push(data); queueMicrotask(() => {
    this.onmessage?.({ data: JSON.stringify(['OK', 'wrong-id', true]) })
    this.onmessage?.({ data: JSON.stringify(['OK', event.id, true]) })
  }) }
  close() { this.onclose?.() }
}
beforeEach(() => { vi.clearAllMocks(); RelaySocket.sent = []; vi.stubGlobal('WebSocket', RelaySocket) })
afterEach(() => vi.unstubAllGlobals())
describe('reviewed feedback publication', () => {
  it('rejects private destinations and credentials', () => {
    for (const url of ['https://127.0.0.1', 'https://[::1]', 'https://private.local', 'https://a:b@example.org', 'http://example.org', 'https://example.org?token=secret']) expect(() => publicDestination(url, 'https:')).toThrow()
    expect(publicDestination('https://media.example.org/', 'https:')).toBe('https://media.example.org')
  })
  it('performs no RPC, upload, signing or relay send without explicit review', async () => {
    const fetch = vi.fn(); vi.stubGlobal('fetch', fetch)
    await expect(publishFeedback(draft(), identity, false, vi.fn())).rejects.toThrow('Review')
    expect(rpcClient.call).not.toHaveBeenCalled(); expect(fetch).not.toHaveBeenCalled(); expect(RelaySocket.sent).toEqual([])
  })
  it('retries only the retained event and persists the exact acknowledgement', async () => {
    const original = draft()
    const started = { ...original, attempts: [{ id: 'attempt', started_at: 123, results: [] }] }
    vi.mocked(rpcClient.call).mockImplementation(async request => {
      if (request.method === 'feedback.get') return original
      if (request.params?.operation === 'begin-send') return started
      if (request.params?.operation === 'finish-send') return { ...started, attempts: [{ ...started.attempts[0], results: request.params.results }] }
      throw new Error(`Unexpected ${request.method}`)
    })
    const result = await publishFeedback(original, identity, true, vi.fn())
    expect(result.attempts[0]?.results[0]?.outcome).toBe('accepted')
    expect(RelaySocket.sent).toEqual([JSON.stringify(['EVENT', event])])
    expect(vi.mocked(rpcClient.call).mock.calls.some(([r]) => r.method === 'identity.nostr-sign')).toBe(false)
  })
  it('does not resend an already accepted original', async () => {
    const saved = draft(); saved.attempts = [{ id: 'attempt', started_at: 123, results: [{ relay: 'wss://relay.example.org', outcome: 'accepted' }] }]
    vi.mocked(rpcClient.call).mockResolvedValue(saved)
    await publishFeedback(saved, identity, true, vi.fn())
    expect(RelaySocket.sent).toEqual([])
  })
  it('rejects a valid signature over changed reviewed content before retention or relay send', async () => {
    const original = draft(false)
    const changed = finalizeEvent({ kind: event.kind, created_at: event.created_at, tags: event.tags, content: 'unreviewed' }, keys)
    vi.mocked(rpcClient.call).mockImplementation(async request => request.method === 'feedback.get' ? original : changed)
    await expect(publishFeedback(original, identity, true, vi.fn())).rejects.toThrow('Signer changed')
    expect(RelaySocket.sent).toEqual([])
    expect(vi.mocked(rpcClient.call).mock.calls.some(([r]) => r.method === 'feedback.retain-reviewed')).toBe(false)
  })
  it('rejects changed retained signatures, preview bindings and attachments before sending', () => {
    const original = draft()
    const wrong = finalizeEvent({ kind: event.kind, created_at: event.created_at, tags: event.tags, content: 'changed' }, keys)
    expect(() => validateReviewedFeedback({ ...original, signed_event: wrong }, original)).toThrow('differs')
    expect(() => validateReviewedFeedback({ ...original, signed_event: { ...event, sig: '0'.repeat(128) } }, original)).toThrow('signature')
    expect(() => validateReviewedFeedback({ ...original, destination: { ...original.destination!, relays: ['wss://other.example.org'] } }, original)).toThrow('changed')
    expect(() => validateReviewedFeedback({ ...original, attachments: [{ sha256: 'a'.repeat(64), bytes: 1, width: 1, height: 1, uploaded: false }] }, original)).toThrow('changed')
    expect(RelaySocket.sent).toEqual([])
  })
  it('revalidates begin-send response before opening a relay', async () => {
    const original = draft()
    vi.mocked(rpcClient.call).mockImplementation(async request => request.method === 'feedback.get' ? original : { ...original, signed_event: { ...event, sig: '0'.repeat(128) } })
    await expect(publishFeedback(original, identity, true, vi.fn())).rejects.toThrow('signature')
    expect(RelaySocket.sent).toEqual([])
  })
  it('does not accept an acknowledgement for another event', async () => {
    vi.useFakeTimers()
    class WrongAck extends RelaySocket {
      override send() { queueMicrotask(() => this.onmessage?.({ data: JSON.stringify(['OK', 'another-event', true]) })) }
    }
    vi.stubGlobal('WebSocket', WrongAck)
    const result = sendFeedbackEvent('wss://relay.example.org', event)
    await vi.advanceTimersByTimeAsync(15001)
    expect(await result).toBe('timeout')
    vi.useRealTimers()
  })
})
