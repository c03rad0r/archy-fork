// Native replacement for iframe lifetime/handshake regressions. A tab switch
// retains the same Vue component, composer and bridge without reloading state.
import { flushPromises, mount } from '@vue/test-utils'
import { KeepAlive, defineComponent, h, ref } from 'vue'
import { afterEach, describe, expect, it, vi } from 'vitest'
import Chat from '../Chat.vue'
import { archyBridge } from '@aiui/app/services/archyBridge'

const providerSync = vi.hoisted(() => vi.fn(async () => {}))
vi.mock('@/components/AIConnectionModal.vue', () => ({ default: { template: '<div />', methods: { checkNeeded: async () => false, syncSelection: providerSync } } }))
vi.mock('@aiui/app/NativeShell.vue', () => ({ default: { template: '<input data-native-composer v-model="draft" />', data: () => ({ draft: '' }) } }))
const replace = vi.fn()
const route = { path: '/dashboard/chat', query: {} as Record<string, string> }
vi.mock('vue-router', () => ({ useRouter: () => ({ back: vi.fn(), push: vi.fn(), replace }), useRoute: () => route }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
vi.mock('@/composables/useDemoIntro', () => ({ IS_DEMO: false }))
vi.mock('@/services/contextBroker', () => ({ ContextBroker: { native: () => ({ start: vi.fn(), stop: vi.fn(), receiveNative: vi.fn() }) } }))

function host() {
  const show = ref(true)
  const wrapper = mount(defineComponent({ setup: () => () => h(KeepAlive, null, { default: () => show.value ? h(Chat) : h('div', 'other') }) }))
  return { wrapper, show }
}
afterEach(() => { route.query = {}; replace.mockClear(); providerSync.mockClear(); vi.useRealTimers() })

describe('Native assistant lifecycle', () => {
  it('mounts native content with no shell iframe and preserves its composer across resize and tab changes', async () => {
    const { wrapper, show } = host()
    await flushPromises()
    expect(wrapper.find('iframe').exists()).toBe(false)
    const composer = wrapper.find('[data-native-composer]')
    await composer.setValue('unsent draft')
    const element = composer.element
    archyBridge.init()
    expect(wrapper.find('[data-testid="native-assistant"]').exists()).toBe(true)
    window.dispatchEvent(new Event('resize'))
    show.value = false; await flushPromises()
    show.value = true; await flushPromises()
    expect(wrapper.find('[data-native-composer]').element).toBe(element)
    expect((element as HTMLInputElement).value).toBe('unsent draft')
    expect(wrapper.find('[title="chat.aiuiConnected"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it('delivers a queued ask once through the direct bridge, without reloading the component', async () => {
    route.query = { ask: 'why is bitcoin syncing slowly', askedAt: '111' }
    const receive = vi.fn()
    const unsubscribe = archyBridge.onPrefill(receive)
    const { wrapper } = host()
    await flushPromises()
    expect(receive).not.toHaveBeenCalled()
    archyBridge.init()
    await flushPromises()
    expect(receive).toHaveBeenCalledExactlyOnceWith('why is bitcoin syncing slowly')
    expect(replace).toHaveBeenCalledWith({ path: '/dashboard/chat', query: {} })
    unsubscribe(); wrapper.unmount()
  })

  it('does not accept ready, setup, requests or confirmations from any window message', async () => {
    const { wrapper } = host()
    for (const origin of [window.location.origin, 'null', 'https://evil.example']) {
      for (const type of ['ready', 'ai:setup-request', 'chat:request', 'action:request', 'tool:confirm']) {
        window.dispatchEvent(new MessageEvent('message', { source: window, origin, data: { type } }))
      }
    }
    await flushPromises()
    expect(wrapper.find('[title="chat.aiuiConnected"]').exists()).toBe(false)
    expect(wrapper.find('.chat-loading').exists()).toBe(true)
    wrapper.unmount()
  })

  it('bounds loading without claiming the native assistant connected', async () => {
    vi.useFakeTimers()
    const { wrapper } = host()
    await vi.advanceTimersByTimeAsync(7999)
    expect(wrapper.find('.chat-loading').exists()).toBe(true)
    await vi.advanceTimersByTimeAsync(1)
    expect(wrapper.find('.chat-loading').exists()).toBe(false)
    expect(wrapper.find('[title="chat.aiuiConnected"]').exists()).toBe(false)
    wrapper.unmount()
  })
})
