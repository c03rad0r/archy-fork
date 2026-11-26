import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { ref } from 'vue'

const transport = vi.hoisted(() => ({ request: vi.fn(), embedded: false, setup: vi.fn(), chat: vi.fn() }))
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
vi.mock('@aiui/app/services/archyBridge', () => ({ archyBridge: { isInArchy: () => transport.embedded, onPrefill: () => () => {}, onProviderConfigured: () => () => {}, requestAISetup: (...args: unknown[]) => transport.setup(...args), sendChat: (...args: unknown[]) => transport.chat(...args) } }))
vi.mock('@aiui/app/composables/useArchy', () => ({ useArchy: () => ({ isEmbedded: ref(transport.embedded), buildArchyContext: () => '' }) }))
vi.mock('@aiui/app/composables/useContentPanel', () => ({ useContentPanel: () => ({ updatePanelFromText: vi.fn(), panelOpen: ref(false), panelFilms: ref([]), panelTitle: ref(''), activeTab: ref(''), availableTabs: ref([]), setActiveTab: vi.fn(), enterDesignSystemMode: vi.fn(), beginArchyContentLoad: vi.fn(), setArchyContent: vi.fn(), selectedTurnId: ref(null), clearTurnContent: vi.fn() }) }))
vi.mock('@aiui/app/composables/useCodeContext', () => ({ useCodeContext: () => ({ isCodeMode: ref(false), activeProject: ref(null), enterCodeMode: vi.fn(), exitCodeMode: vi.fn() }) }))
vi.mock('@aiui/app/composables/useComparisonMode', () => ({ useComparisonMode: () => ({ isComparing: ref(false), isAnyStreaming: ref(false), stopComparison: vi.fn() }) }))
vi.mock('@aiui/app/composables/useVisualViewport', () => ({ useVisualViewport: () => ({ isKeyboardOpen: ref(false) }) }))
vi.mock('@aiui/app/composables/useFederatedSearch', () => ({ useFederatedSearch: () => ({ results: ref([]), isSearching: ref(false), search: vi.fn(), clear: vi.fn() }) }))
vi.mock('@tanstack/vue-virtual', () => ({ useVirtualizer: () => ref({ getTotalSize: () => 0, getVirtualItems: () => [], scrollToIndex: vi.fn() }) }))
vi.mock('@aiui/app/components/chat/ChatHeader.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/ChatMessage.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/StreamingDots.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/PromptIndex.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/ChatHistory.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/BranchSwitcher.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/ChatSearch.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/ContextBar.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/ComparisonView.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/PersonaSelector.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/chat/SettingsModal.vue', () => ({ default: { name: 'SettingsModal', props: ['open'], template: '<div data-setup v-if="open">Setup</div>' } }))
vi.mock('@aiui/app/components/chat/PromptPalette.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/ui/SearchResults.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/components/ui/ErrorBoundary.vue', () => ({ default: { template: '<slot />' } }))

import ChatWindow from '@aiui/app/components/chat/ChatWindow.vue'
import ChatInput from '@aiui/app/components/chat/ChatInput.vue'
import { useAI } from '@aiui/app/composables/useAI'
import { useChatStore } from '@aiui/app/stores/chat'

let wrapper: ReturnType<typeof mount>
let ai: ReturnType<typeof useAI>
let complete: (value: unknown) => void
let reject: (reason: unknown) => void
const submissions = () => transport.request.mock.calls.filter(([url, init]) => String(url).includes('/routstr/chat/completions') && init?.method === 'POST')
async function start(doubleSubmit = false, prepare?: () => Promise<void>) {
  const pinia = createPinia(); setActivePinia(pinia)
  const store = useChatStore(); store.webSearchEnabled = false
  await flushPromises()
  // Wait for the real asynchronous seed owner before creating the test chat.
  await vi.waitFor(() => {
    expect(store.conversations.has('aiui-guide')).toBe(true)
    expect(store.conversations.has('node-demo')).toBe(true)
  })
  // The store auto-names the first user turn; legacy auto-title is observed below.
  store.createConversation('Synthetic draft test')
  ai = useAI(); ai.setProvider('routstr'); ai.needsApiKey.value = false; ai.needsFunding.value = false
  wrapper = mount(ChatWindow, { global: { plugins: [pinia], stubs: { RouterLink: true } } })
  await wrapper.get('textarea').setValue('  Keep this prompt  ')
  await prepare?.()
  wrapper.get('[aria-label="Send message"]').element.dispatchEvent(new MouseEvent('click', { bubbles: true }))
  if (doubleSubmit) wrapper.get('textarea').element.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
  await flushPromises()
  expect(submissions()).toHaveLength(1)
  return store
}
beforeEach(() => {
  localStorage.clear(); transport.embedded = false; transport.setup.mockReset(); transport.chat.mockReset()
  const response = new Promise((res, rej) => { complete = res; reject = rej })
  transport.request.mockReset().mockImplementation((url: string) => {
    if (url.includes('/routstr/chat/completions')) return response
    return Promise.resolve({ ok: false, status: 503, text: async () => 'Synthetic catalog unavailable', json: async () => ({}) })
  })
})
afterEach(() => { wrapper?.unmount() })

describe('C07 real ChatInput → ChatWindow → useAI draft preservation', () => {
  it('releases a rejected consumer invocation without clearing a newer draft', async () => {
    const submit = vi.fn(() => new Promise<void>((_resolve, rejectSubmit) => { reject = rejectSubmit }))
    wrapper = mount(ChatInput, { props: { submit } })
    await wrapper.get('textarea').setValue('original')
    await wrapper.get('[aria-label="Send message"]').trigger('click')
    await wrapper.get('textarea').setValue('newer')
    expect(wrapper.get('[aria-label="Send message"]').attributes('disabled')).toBeDefined()
    reject(new Error('Synthetic consumer exception'))
    await flushPromises()
    expect(wrapper.get('textarea').element.value).toBe('newer')
    expect(wrapper.get('[aria-label="Send message"]').attributes('disabled')).toBeUndefined()
    expect(submit).toHaveBeenCalledTimes(1)
  })
  it('does not replay a retained draft after provider selection changes', async () => {
    await start()
    complete({ ok: false, status: 401, text: async () => '' })
    await flushPromises()
    const claudeCalls = () => transport.request.mock.calls.filter(([url]) => String(url).includes('/claude/'))
    // A handled primary refusal must not start a secondary title request.
    // Provider selection must not replay the retained draft or trigger a title.
    expect(claudeCalls()).toHaveLength(0)
    const before = transport.request.mock.calls.length
    ai.setProvider('claude')
    await flushPromises()
    expect(submissions()).toHaveLength(1)
    expect(claudeCalls()).toHaveLength(0)
    expect(transport.request.mock.calls).toHaveLength(before)
    expect(wrapper.get('textarea').element.value).toBe('  Keep this prompt  ')
  })
  it.each([401, 403, 429, 502, 503])('retains draft for HTTP %s and does not replay on setup close', async status => {
    const store = await start()
    complete({ ok: false, status, text: async () => '' })
    await flushPromises()
    expect(store.messages.at(-1)?.content).toContain(`Routstr error ${status}`)
    expect(wrapper.get('textarea').element.value).toBe('  Keep this prompt  ')
    expect(wrapper.find('[data-setup]').exists()).toBe(status === 401 || status === 403)
    const settings = wrapper.findComponent({ name: 'SettingsModal' })
    expect(settings.exists()).toBe(true)
    settings.vm.$emit('update:open', false)
    await flushPromises()
    expect(wrapper.find('[data-setup]').exists()).toBe(false)
    expect(submissions()).toHaveLength(1)
  })
  it('retains draft on a rejected transport', async () => {
    const store = await start()
    reject(new Error('Synthetic connection outage'))
    await flushPromises()
    expect(store.messages.at(-1)?.content).toContain('Synthetic connection outage')
    expect(wrapper.get('textarea').element.value).toBe('  Keep this prompt  ')
    expect(submissions()).toHaveLength(1)
  })
  it('opens embedded setup without replay or draft loss', async () => {
    transport.embedded = true
    await start()
    complete({ ok: false, status: 402, text: async () => '' })
    await flushPromises()
    expect(transport.setup).toHaveBeenCalledWith('funding')
    expect(wrapper.get('textarea').element.value).toBe('  Keep this prompt  ')
    expect(submissions()).toHaveLength(1)
  })
  it('clears the submitted draft after a displayed answer', async () => {
    const store = await start()
    complete({ ok: true, status: 200, text: async () => JSON.stringify({ choices: [{ message: { content: 'Synthetic answer' } }] }) })
    await flushPromises()
    expect(store.messages.at(-1)?.content).toBe('Synthetic answer')
    expect(wrapper.get('textarea').element.value).toBe('')
    expect(submissions()).toHaveLength(1)
  })
  it.each(['replacement draft', '', '  Keep this prompt  '])('does not replace newer text %j on delayed failure', async newer => {
    await start()
    await wrapper.get('textarea').setValue('intermediate draft')
    await wrapper.get('textarea').setValue(newer)
    complete({ ok: false, status: 503, text: async () => '' })
    await flushPromises()
    expect(wrapper.get('textarea').element.value).toBe(newer)
    expect(submissions()).toHaveLength(1)
  })
  it('keeps attachment ownership when user replaces an image during a pending request', async () => {
    async function attach(name: string) {
      const input = wrapper.get('input[type=file]')
      Object.defineProperty(input.element, 'files', { configurable: true, value: [new File([name], `${name}.png`, { type: 'image/png' })] })
      await input.trigger('change')
      await vi.waitFor(() => expect(wrapper.findAll('img')).toHaveLength(1))
    }
    const store = await start(false, async () => { await attach('original') })
    const original = store.messages.find(m => m.role === 'user')?.images?.[0]?.data
    expect(original).toBeTruthy()
    const sentBody = JSON.parse(String(submissions()[0]?.[1]?.body))
    expect(sentBody.messages.at(-1).content).toEqual(expect.arrayContaining([
      expect.objectContaining({ type: 'image_url', image_url: { url: `data:image/png;base64,${original}` } }),
    ]))
    await attach('newer')
    const newer = wrapper.get('img').attributes('src')
    expect(newer).not.toContain(original)
    complete({ ok: false, status: 503, text: async () => '' })
    await flushPromises()
    expect(wrapper.get('img').attributes('src')).toBe(newer)
    expect(submissions()).toHaveLength(1)
  })
  it('holds the pending guard after Stop until the original invocation settles', async () => {
    await start()
    await wrapper.get('[aria-label="Stop generation"]').trigger('click')
    await wrapper.get('textarea').trigger('keydown', { key: 'Enter' })
    expect(submissions()).toHaveLength(1)
    complete({ ok: true, status: 200, text: async () => JSON.stringify({ choices: [{ message: { content: 'Late synthetic response' } }] }) })
    await flushPromises()
    expect(wrapper.get('textarea').element.value).toBe('  Keep this prompt  ')
    expect(submissions()).toHaveLength(1)
  })
  it('retries only after a fresh explicit click', async () => {
    await start()
    complete({ ok: false, status: 503, text: async () => '' })
    await flushPromises()
    expect(submissions()).toHaveLength(1)
    await wrapper.get('[aria-label="Send message"]').trigger('click')
    await flushPromises()
    expect(submissions()).toHaveLength(2)
  })
  it('preserves a reply quote on refused submission', async () => {
    await start(false, async () => {
      ;(wrapper.vm as unknown as { handleReply: (id: string, content: string) => void }).handleReply('synthetic-id', 'Keep quote')
    })
    complete({ ok: false, status: 402, text: async () => '' })
    await flushPromises()
    expect(wrapper.findComponent(ChatInput).props('replyTo')).toEqual({ messageId: 'synthetic-id', excerpt: 'Keep quote' })
  })
  it('blocks a same-tick click plus Enter while the consumer is pending', async () => {
    await start(true)
    complete({ ok: false, status: 503, text: async () => 'Synthetic outage' })
    await flushPromises()
    expect(submissions()).toHaveLength(1)
    expect(wrapper.get('[role="status"]').text()).toContain('Check the conversation before sending again')
  })
  it('keeps the original draft through a synthetic unfunded refusal without replay', async () => {
    const store = await start()
    complete({ ok: false, status: 402, text: async () => JSON.stringify({ error: { message: 'Synthetic allowance refusal' } }) })
    await flushPromises()
    expect(store.messages.at(-1)?.content).toContain('Synthetic allowance refusal')
    expect(wrapper.find('[data-setup]').exists()).toBe(true)
    expect(wrapper.get('textarea').element.value).toBe('  Keep this prompt  ')
    expect(submissions()).toHaveLength(1)
  })
})

describe('Independent C07 review controls', () => {
  it('does not send the retained prompt again on held-Enter repeat after displayed success', async () => {
    await start()
    complete({ ok: true, status: 200, text: async () => JSON.stringify({ choices: [{ message: { content: 'Synthetic answer' } }] }) })
    await flushPromises()
    await wrapper.get('textarea').trigger('keydown', { key: 'Enter', repeat: true })
    await flushPromises()
    expect(submissions()).toHaveLength(1)
  })
  it('does not send the retained prompt again on held-Enter repeat after handled refusal', async () => {
    await start()
    complete({ ok: false, status: 503, text: async () => '' })
    await flushPromises()
    await wrapper.get('textarea').trigger('keydown', { key: 'Enter', repeat: true })
    await flushPromises()
    expect(submissions()).toHaveLength(1)
  })
  it.each(['replace', 'cancel'])('keeps the newer reply owner after %s during pending failure', async action => {
    await start(false, async () => {
      ;(wrapper.vm as any).handleReply('old', 'Old quote')
    })
    if (action === 'replace') (wrapper.vm as any).handleReply('new', 'New quote')
    else await wrapper.get('[aria-label="Cancel reply"]').trigger('click')
    complete({ ok: false, status: 503, text: async () => '' })
    await flushPromises()
    expect(wrapper.findComponent(ChatInput).props('replyTo')).toEqual(action === 'replace' ? { messageId: 'new', excerpt: 'New quote' } : null)
  })
  it('does not copy a sent image or quote into the next prompt', async () => {
    const store = await start(false, async () => {
      ;(wrapper.vm as any).handleReply('old', 'Old quote')
      const input = wrapper.get('input[type=file]')
      Object.defineProperty(input.element, 'files', { configurable: true, value: [new File(['old image'], 'old.png', { type: 'image/png' })] })
      await input.trigger('change')
      await vi.waitFor(() => expect(wrapper.findAll('img')).toHaveLength(1))
    })
    complete({ ok: true, status: 200, text: async () => JSON.stringify({ choices: [{ message: { content: 'Synthetic answer' } }] }) })
    await flushPromises()
    await wrapper.get('textarea').setValue('Unrelated next prompt')
    await wrapper.get('textarea').trigger('keydown', { key: 'Enter' })
    await flushPromises()
    const users = store.messages.filter(m => m.role === 'user')
    expect(users).toHaveLength(2)
    expect(users[1].content).toBe('Unrelated next prompt')
    expect(users[1].images).toBeUndefined()
    expect(submissions()).toHaveLength(2)
  })
})
