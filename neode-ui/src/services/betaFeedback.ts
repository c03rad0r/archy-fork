import { rpcClient } from '@/api/rpc-client'
import { nip19, verifyEvent, type Event } from 'nostr-tools'
import { nsiteIdentities, type NsiteIdentity } from './nsitePublishing'

export interface FeedbackOperation { method: string; error_code?: number; correlation_id?: string }
export interface FeedbackDescription { subject: string; description: string; reproduction: string; expected: string; actual: string }
export interface FeedbackAttachment { sha256: string; bytes: number; width: number; height: number; uploaded: boolean }
export interface FeedbackDraft {
  id: string; author_pubkey: string; description: FeedbackDescription; diagnostics: Record<string, unknown>; diagnostic_sections: string[]
  preview: Omit<Event, 'id' | 'sig'>; review_digest: string; signed_event: Event | null
  destination: { relays: string[]; server: string | null; repository_event: string; server_list_event: string | null } | null
  attachments: FeedbackAttachment[]
  attempts: { id: string; started_at: number; results: { relay: string; outcome: 'accepted' | 'rejected' | 'timeout' }[] }[]
}
export const feedbackIdentities = nsiteIdentities
const owner = nip19.decode('npub1w3sqdkrhn0gyuvsex32effzgnfpyde6qrrc4u467flg5e9txh4wsfn5vjg').data as string
const call = <T>(method: string, params: Record<string, unknown>) => rpcClient.call<T>({ method, params, maxRetries: 0, timeout: 30000 })
export const collectFeedback = (identity: NsiteIdentity, description: FeedbackDescription, operation?: FeedbackOperation) => {
  const errors = (window as unknown as { __archyErrors?: { message?: unknown }[] }).__archyErrors
  const browser_errors = Array.isArray(errors) ? errors.slice(-10).flatMap(e => typeof e.message === 'string' && new TextEncoder().encode(e.message).length <= 512 ? [e.message] : []) : []
  return call<FeedbackDraft>('feedback.collect', { identity_id: identity.id, description, browser_errors, operation })
}
export const loadFeedback = (id: string) => call<FeedbackDraft>('feedback.get', { id })
const manage = <T>(operation: string, params: Record<string, unknown>) => call<T>('feedback.manage', { operation, ...params })

export function publicDestination(raw: string, protocol: 'wss:' | 'https:'): string {
  const url = new URL(raw)
  if (raw.length > 300 || url.protocol !== protocol || url.username || url.password || url.search || url.hash || (url.port && url.port !== '443') || !url.hostname.includes('.') || /^[\d.]+$/.test(url.hostname) || url.hostname.includes(':') || /\.(local|internal|onion)$/.test(url.hostname)) throw new Error('Choose a secure public destination without credentials')
  return url.href.replace(/\/$/, '')
}

/** Read only signed public metadata; no publication or upload occurs. */
function readEvents(relay: string, filter: Record<string, unknown>): Promise<Event[]> {
  return new Promise(resolve => {
    const found: Event[] = []
    let socket: WebSocket
    try { socket = new WebSocket(publicDestination(relay, 'wss:')) } catch { resolve([]); return }
    const id = crypto.randomUUID()
    let finished = false
    const finish = () => { if (finished) return; finished = true; clearTimeout(timer); socket.close(); resolve(found) }
    const timer = setTimeout(finish, 8000)
    socket.onopen = () => socket.send(JSON.stringify(['REQ', id, filter]))
    socket.onerror = finish; socket.onclose = finish
    socket.onmessage = message => {
      if (typeof message.data !== 'string' || message.data.length > 65536) return
      try {
        const value = JSON.parse(message.data)
        if (value[0] === 'EOSE' && value[1] === id) { finish(); return }
        if (value[0] === 'EVENT' && value[1] === id && found.length < 5 && verifyEvent(value[2])) found.push(value[2])
      } catch { /* Untrusted relay message. */ }
    }
  })
}

export async function feedbackDestinations(author: string): Promise<{ repository: Event; serverList: Event | null; servers: string[] }> {
  const configured = await call<{ relays: { url: string; enabled: boolean }[] }>('nostr.list-relays', {})
  const relays = [...new Set(['wss://relay.ngit.dev', ...configured.relays.filter(r => r.enabled).map(r => r.url)])].filter(raw => {
    try { publicDestination(raw, 'wss:'); return true } catch { return false }
  }).slice(0, 4)
  const [repositories, stores] = await Promise.all([
    Promise.all(relays.map(r => readEvents(r, { kinds: [30617], authors: [owner], '#d': ['archy'], limit: 3 }))),
    Promise.all(relays.map(r => readEvents(r, { kinds: [10063], authors: [author], limit: 3 }))),
  ])
  const latest = (events: Event[]) => events.sort((a, b) => b.created_at - a.created_at || a.id.localeCompare(b.id))[0]
  const repository = latest(repositories.flat().filter(e => e.kind === 30617 && e.pubkey === owner && e.tags.some(t => t[0] === 'd' && t[1] === 'archy')))
  if (!repository) throw new Error('The signed repository announcement is unavailable. Your private draft is saved.')
  const serverList = latest(stores.flat().filter(e => e.kind === 10063 && e.pubkey === author)) ?? null
  const servers = [...new Set((serverList?.tags ?? []).filter(t => t[0] === 'server').slice(0, 32).flatMap(t => {
    try { return [publicDestination(t[1] ?? '', 'https:')] } catch { return [] }
  }))]
  return { repository, serverList, servers }
}

export interface FeedbackSummary { id: string; subject: string; created_at: number; published: boolean }
export const listFeedback = () => manage<{ reports: FeedbackSummary[]; unavailable: number }>('list', {})

export const prepareFeedback = (draft: FeedbackDraft, description: FeedbackDescription, diagnosticSections: string[], repository: Event, serverList: Event | null, server: string | null) => manage<FeedbackDraft>('prepare', { id: draft.id, review_digest: draft.review_digest, description, diagnostic_sections: diagnosticSections, repository, server_list: serverList, server })
export async function stageScreenshot(draft: FeedbackDraft, blob: Blob): Promise<FeedbackDraft> {
  if (blob.type !== 'image/png' || blob.size > 1024 * 1024) throw new Error('Use a cropped PNG screenshot of at most 1 MiB')
  const bytes = new Uint8Array(await blob.arrayBuffer())
  let encoded = ''
  for (let offset = 0; offset < bytes.length; offset += 8192) encoded += String.fromCharCode(...bytes.subarray(offset, offset + 8192))
  return manage<FeedbackDraft>('screenshot-store', { id: draft.id, review_digest: draft.review_digest, png_base64: btoa(encoded) })
}
export const removeScreenshot = (draft: FeedbackDraft, sha256: string) => manage<FeedbackDraft>('screenshot-remove', { id: draft.id, review_digest: draft.review_digest, sha256 })
export async function retainedScreenshot(draft: FeedbackDraft, sha256: string): Promise<Blob> {
  const data = await manage<{ png_base64: string }>('screenshot-get', { id: draft.id, sha256 })
  const bytes = Uint8Array.from(atob(data.png_base64), c => c.charCodeAt(0))
  if (await hash(bytes) !== sha256) throw new Error('Retained screenshot differs from its reviewed bytes')
  return new Blob([bytes], { type: 'image/png' })
}
async function hash(bytes: Uint8Array): Promise<string> {
  return Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', bytes as Uint8Array<ArrayBuffer>)), b => b.toString(16).padStart(2, '0')).join('')
}
async function signExact(identity: NsiteIdentity, template: Record<string, unknown>): Promise<Event> {
  const event = await call<Event>('identity.nostr-sign', { id: identity.id, event: template })
  if (!verifyEvent(event) || event.pubkey !== identity.nostr_pubkey) throw new Error('Signer returned a different public author')
  for (const field of ['kind', 'created_at', 'content', 'tags']) {
    if (JSON.stringify(event[field as keyof Event]) !== JSON.stringify(template[field])) throw new Error('Signer changed the reviewed event')
  }
  return event
}
async function boundedBytes(response: Response, maximum: number): Promise<Uint8Array> {
  if (!response.ok || !response.body) throw new Error('Screenshot storage did not confirm the request')
  const reader = response.body.getReader()
  const result = new Uint8Array(maximum)
  let offset = 0
  try {
    while (true) {
      const next = await reader.read(); if (next.done) break
      if (offset + next.value.length > maximum) throw new Error('Screenshot response exceeded its bound')
      result.set(next.value, offset); offset += next.value.length
    }
    return result.slice(0, offset)
  } finally { await reader.cancel() }
}

/** Reject corrupted retained state before any upload or relay connection. */
export function validateReviewedFeedback(draft: FeedbackDraft, reviewed: FeedbackDraft): void {
  if (draft.id !== reviewed.id || draft.author_pubkey !== reviewed.author_pubkey || draft.review_digest !== reviewed.review_digest
    || JSON.stringify(draft.preview) !== JSON.stringify(reviewed.preview)
    || JSON.stringify(draft.destination) !== JSON.stringify(reviewed.destination)
    || JSON.stringify(draft.attachments.map(({ uploaded: _uploaded, ...image }) => image)) !== JSON.stringify(reviewed.attachments.map(({ uploaded: _uploaded, ...image }) => image))) {
    throw new Error('Report changed. Review its saved preview again.')
  }
  if (draft.signed_event) {
    // Clone removes nostr-tools verification cache symbols from mutable objects.
    const event: Event = JSON.parse(JSON.stringify(draft.signed_event))
    if (!verifyEvent(event) || event.pubkey !== draft.author_pubkey) throw new Error('Retained report signature or author is invalid')
    for (const field of ['pubkey', 'kind', 'created_at', 'content', 'tags'] as const) {
      if (JSON.stringify(event[field]) !== JSON.stringify(draft.preview[field])) throw new Error('Retained signed report differs from the reviewed event')
    }
    if (reviewed.signed_event && event.id !== reviewed.signed_event.id) throw new Error('Retained report identity changed')
  }
}

/** The caller must have displayed exact preview, author, destinations and pixels. */
export async function publishFeedback(initial: FeedbackDraft, identity: NsiteIdentity, acknowledged: boolean, changed: (draft: FeedbackDraft) => void): Promise<FeedbackDraft> {
  if (!acknowledged || identity.is_node || identity.nostr_pubkey !== initial.author_pubkey) throw new Error('Review the report and selected public author before publishing')
  let draft = await loadFeedback(initial.id)
  validateReviewedFeedback(draft, initial)
  const destination = draft.destination
  if (!destination) throw new Error('Choose verified destinations first')
  for (const image of draft.attachments.filter(a => !a.uploaded)) {
    if (!destination.server) throw new Error('Choose the screenshot storage server')
    const server = publicDestination(destination.server, 'https:')
    const blob = await retainedScreenshot(draft, image.sha256)
    const now = Math.floor(Date.now() / 1000)
    const authorization = await signExact(identity, { kind: 24242, created_at: now, content: 'Upload this reviewed beta feedback screenshot', tags: [['t', 'upload'], ['x', image.sha256], ['size', String(image.bytes)], ['server', new URL(server).host], ['expiration', String(now + 300)]] })
    const encoded = btoa(JSON.stringify(authorization))
    const response = await fetch(`${server}/upload`, { method: 'PUT', credentials: 'omit', redirect: 'error', signal: AbortSignal.timeout(30000), headers: { Authorization: `Nostr ${encoded}`, 'Content-Type': 'image/png', 'X-SHA-256': image.sha256 }, body: blob })
    if (response.status === 402) throw new Error('This storage server requires payment. No payment was made. Your report remains private; choose another configured server.')
    const descriptor = JSON.parse(new TextDecoder().decode(await boundedBytes(response, 8192)))
    if (descriptor.sha256 !== image.sha256 || descriptor.size !== image.bytes) throw new Error('Screenshot upload receipt differs. The server may retain the uploaded copy.')
    const bytes = await boundedBytes(await fetch(`${server}/${image.sha256}.png`, { credentials: 'omit', redirect: 'error', signal: AbortSignal.timeout(30000) }), image.bytes)
    if (bytes.length !== image.bytes || await hash(bytes) !== image.sha256) throw new Error('Screenshot readback differs. The server may retain the uploaded copy.')
    draft = await manage<FeedbackDraft>('upload-receipt', { id: draft.id, review_digest: draft.review_digest, sha256: image.sha256, reviewed_pixels_and_public_store: true })
    changed(draft)
  }
  if (!draft.signed_event) {
    const event = await signExact(identity, draft.preview)
    draft = await call<FeedbackDraft>('feedback.retain-reviewed', { id: draft.id, review_digest: draft.review_digest, acknowledge_public: true, event })
    changed(draft)
  }
  draft = await manage<FeedbackDraft>('begin-send', { id: draft.id, review_digest: draft.review_digest, acknowledge_public: true })
  validateReviewedFeedback(draft, initial)
  changed(draft)
  if (draft.attempts.some(a => a.results.some(r => r.outcome === 'accepted'))) return draft
  const attempt = draft.attempts[draft.attempts.length - 1]
  if (!attempt || !draft.signed_event) throw new Error('The original signed report is unavailable')
  const results = await Promise.all(destination.relays.map(async relay => ({ relay, outcome: await sendFeedbackEvent(relay, draft.signed_event!) })))
  draft = await manage<FeedbackDraft>('finish-send', { id: draft.id, attempt_id: attempt.id, results })
  changed(draft)
  if (!results.some(r => r.outcome === 'accepted')) throw new Error('No relay confirmed the report. The exact signed report is saved; retry sends the same issue.')
  return draft
}

export function sendFeedbackEvent(relay: string, event: Event): Promise<'accepted' | 'rejected' | 'timeout'> {
  return new Promise(resolve => {
    let socket: WebSocket
    try { socket = new WebSocket(publicDestination(relay, 'wss:')) } catch { resolve('timeout'); return }
    let settled = false
    const finish = (outcome: 'accepted' | 'rejected' | 'timeout') => { if (settled) return; settled = true; clearTimeout(timer); socket.close(); resolve(outcome) }
    const timer = setTimeout(() => finish('timeout'), 15000)
    socket.onopen = () => socket.send(JSON.stringify(['EVENT', event]))
    socket.onerror = () => finish('timeout'); socket.onclose = () => finish('timeout')
    socket.onmessage = message => {
      if (typeof message.data !== 'string' || message.data.length > 8192) return
      try {
        const value = JSON.parse(message.data)
        if (value[0] === 'OK' && value[1] === event.id && typeof value[2] === 'boolean') finish(value[2] ? 'accepted' : 'rejected')
      } catch { /* Ignore unrelated or malformed responses. */ }
    }
  })
}
