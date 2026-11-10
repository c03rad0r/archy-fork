import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { ref } from 'vue'

// Real useAI, its provider helpers and the real chat store. Only external
// transport, persistence, secrets and unrelated context are synthetic.
const transport = vi.hoisted(() => ({ request: vi.fn(), embedded: false, chat: vi.fn() }))
vi.mock('@aiui/app/utils/api-fetch', () => ({ apiFetch: (...args: unknown[]) => transport.request(...args) }))
vi.mock('@aiui/app/utils/key-vault', () => ({ getApiKey: async () => null }))
vi.mock('@aiui/app/utils/idb-storage', () => ({ isIDBAvailable: () => false, saveConversation: vi.fn(), loadAllConversations: async () => new Map(), deleteConversation: vi.fn() }))
vi.mock('@aiui/app/composables/useWebSearch', () => ({ searchWeb: async () => [] }))
vi.mock('@aiui/app/mocks/films', () => ({ mockFilms: [] }))
vi.mock('@aiui/app/mocks/songs', () => ({ mockSongs: [] }))
vi.mock('@aiui/app/mocks/podcasts', () => ({ mockPodcasts: [] }))
vi.mock('@aiui/app/stores/personas', () => ({ usePersonaStore: () => ({ defaultPersona: null }) }))
vi.mock('@aiui/app/stores/memory', () => ({ useMemoryStore: () => ({ buildMemoryContext: () => '' }) }))
vi.mock('@aiui/app/stores/settings', () => ({ useSettingsStore: () => ({ settings: { useOwnApiKey: false } }) }))
vi.mock('@aiui/app/services/archyBridge', () => ({ archyBridge: { isInArchy: () => transport.embedded, onProviderConfigured: () => () => {}, requestAISetup: vi.fn(), sendChat: (...args: unknown[]) => transport.chat(...args) } }))
vi.mock('@aiui/app/composables/useArchy', () => ({ useArchy: () => ({ isEmbedded: ref(transport.embedded), buildArchyContext: () => '' }) }))
vi.mock('@aiui/app/composables/useContentPanel', () => ({ useContentPanel: () => ({ beginArchyContentLoad: vi.fn(), setArchyContent: vi.fn() }) }))
vi.mock('@aiui/app/composables/useCodeContext', () => ({ useCodeContext: () => ({ isCodeMode: ref(false) }) }))

import { useAI } from '@aiui/app/composables/useAI'
import { useChatStore } from '@aiui/app/stores/chat'

let ai: ReturnType<typeof useAI>
let store: ReturnType<typeof useChatStore>
let primary: () => Promise<unknown>
const prompt = 'Synthetic first turn'
const routstr = '/api/routstr/chat/completions'
const claude = '/api/claude/v1/messages'
const openrouter = '/api/openrouter'
const posts = () => transport.request.mock.calls.filter(([, init]) => init?.method === 'POST')
const titles = () => posts().filter(([, init]) => JSON.parse(init.body).max_tokens === 20)
const response = (status: number, body: string) => ({ ok: status >= 200 && status < 300, status, text: async () => body })
const answer = (text = 'Synthetic answer') => response(200, JSON.stringify({ choices: [{ message: { content: text } }] }))
const settleBackground = () => new Promise(resolve => setTimeout(resolve, 0))
function sse(events: unknown[]) {
  const chunks = events.map(event => new TextEncoder().encode(`data: ${JSON.stringify(event)}\n\n`))
  return { ok: true, body: { getReader: () => ({ read: async () => chunks.length ? { done: false, value: chunks.shift() } : { done: true }, cancel: async () => {} }) } }
}
async function send() {
  // Existing void return remains invocation settlement, never acknowledgement.
  expect(await ai.sendMessage(prompt)).toBeUndefined()
  await settleBackground()
  expect(store.isStreaming).toBe(false)
}
function expectOnlyPrimary(path = routstr) {
  expect(posts().map(([url]) => url)).toEqual([path])
  expect(titles()).toHaveLength(0)
  expect(store.activeConversation?.title).toBe(prompt)
}

beforeEach(async () => {
  localStorage.clear()
  transport.embedded = false
  transport.chat.mockReset()
  primary = async () => response(401, '')
  transport.request.mockReset().mockImplementation((url: string, init?: RequestInit) => {
    if (init?.method === 'POST') {
      if (JSON.parse(String(init.body)).max_tokens === 20) {
        return Promise.resolve({ ok: true, json: async () => ({ content: [{ text: 'Synthetic short title' }] }) })
      }
      return primary()
    }
    // No real catalog access, no refresh timers.
    return Promise.resolve({ ok: false, status: 503 })
  })
  setActivePinia(createPinia())
  store = useChatStore()
  store.webSearchEnabled = false
  // Honor the real demo-seed lifecycle before creating this test's conversation.
  await vi.waitFor(() => {
    expect(store.conversations.has('aiui-guide')).toBe(true)
    expect(store.conversations.has('node-demo')).toBe(true)
  })
  store.createConversation()
  ai = useAI()
  ai.setProvider('routstr')
  ai.needsApiKey.value = false
  ai.needsFunding.value = false
})
afterEach(() => { ai.stopGeneration() })

describe('C07-AUTOTITLE-01 real useAI request sequence', () => {
  it.each([401, 403, 402, 429, 502, 503])('does not title a handled Routstr HTTP %s failure', async status => {
    primary = async () => response(status, '')
    await send()
    expect(store.messages.at(-1)?.content).toBe(`⚠ Routstr error ${status}`)
    expect(ai.needsFunding.value).toBe(status === 402)
    expect(ai.needsApiKey.value).toBe(status === 401 || status === 403)
    expectOnlyPrimary()
    ai.setProvider('claude')
    await settleBackground()
    expectOnlyPrimary()
  })
  it.each(['{}', 'not JSON'])('does not title a rejected response body %s', async body => {
    primary = async () => response(200, body)
    await send()
    expect(store.messages.at(-1)?.content).toMatch(/^⚠ Routstr returned/)
    expectOnlyPrimary()
  })
  it('does not title a thrown primary transport error', async () => {
    primary = async () => { throw new Error('Synthetic outage') }
    await send()
    expect(store.messages.at(-1)?.content).toContain('Connection error: Synthetic outage')
    expectOnlyPrimary()
  })
  it('does not title after Stop even when transport resolves instead of throwing', async () => {
    let complete!: (value: unknown) => void
    primary = () => new Promise(resolve => { complete = resolve })
    const pending = ai.sendMessage(prompt)
    ai.stopGeneration()
    complete(answer())
    await pending
    await settleBackground()
    expect(store.messages.at(-1)?.content).toBe('')
    expectOnlyPrimary()
  })
  it('does not title a thrown AbortError', async () => {
    primary = async () => { throw new DOMException('Synthetic cancellation', 'AbortError') }
    await send()
    expectOnlyPrimary()
  })
  it.each(['claude', 'openrouter'] as const)('does not title handled %s HTTP refusal', async provider => {
    ai.setProvider(provider)
    primary = async () => response(403, 'Synthetic refusal')
    await send()
    expect(store.messages.at(-1)?.content).toContain('Synthetic refusal')
    expectOnlyPrimary(provider === 'claude' ? claude : openrouter)
  })
  it('does not title partial Claude output followed by an explicit SSE error', async () => {
    ai.setProvider('claude')
    primary = async () => sse([
      { type: 'content_block_delta', delta: { text: 'Partial output' } },
      { type: 'error', error: { message: 'Synthetic stream failure' } },
    ])
    await send()
    expect(store.messages.at(-1)?.content).toBe('Partial output⚠ Synthetic stream failure')
    expectOnlyPrimary(claude)
  })
  it('does not title an embedded bridge rejection', async () => {
    ai.setProvider('claude')
    transport.embedded = true
    transport.chat.mockRejectedValue(new Error('Synthetic bridge refusal'))
    await send()
    expect(transport.chat).toHaveBeenCalledExactlyOnceWith(prompt)
    expect(store.messages.at(-1)?.content).toBe('⚠ Synthetic bridge refusal')
    expect(posts()).toHaveLength(0)
  })
  it('preserves the successful first-turn title payload and no second-turn title', async () => {
    primary = async () => answer('⚠ This warning-like text is a valid answer')
    await send()
    expect(posts().map(([url]) => url)).toEqual([routstr, claude])
    expect(JSON.parse(titles()[0][1].body)).toMatchObject({ model: 'claude-haiku-4.5', max_tokens: 20, stream: false })
    expect(store.activeConversation?.title).toBe('Synthetic short title')
    await ai.sendMessage('Synthetic second turn')
    await settleBackground()
    expect(posts().map(([url]) => url)).toEqual([routstr, claude, routstr])
  })
  it('preserves successful Claude stream title behavior', async () => {
    ai.setProvider('claude')
    primary = async () => sse([{ type: 'content_block_delta', delta: { text: 'Synthetic answer' } }])
    await send()
    expect(posts().map(([url]) => url)).toEqual([claude, claude])
    expect(titles()).toHaveLength(1)
  })
  it('does not title a manually renamed conversation', async () => {
    primary = async () => { store.activeConversation!.title = 'User title'; return answer() }
    await send()
    expect(posts().map(([url]) => url)).toEqual([routstr])
    expect(store.activeConversation?.title).toBe('User title')
  })
  it('does not retry automatically and keeps failures local to their invocation', async () => {
    await send()
    expectOnlyPrimary()
    await settleBackground()
    expectOnlyPrimary()
    // A fresh explicit turn in a fresh conversation still gets its existing title.
    store.createConversation()
    primary = async () => answer()
    await send()
    expect(posts().map(([url]) => url)).toEqual([routstr, routstr, claude])
  })
})
