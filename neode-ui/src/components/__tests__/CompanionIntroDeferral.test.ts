import { mount, type VueWrapper } from '@vue/test-utils'
import { rpcClient } from '@/api/rpc-client'
import { nextTick } from 'vue'
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest'
import CompanionIntroOverlay from '../CompanionIntroOverlay.vue'
import { companionIntroRequested, openCompanionIntro } from '@/composables/useCompanionIntro'

vi.mock('qrcode', () => ({ toDataURL: vi.fn().mockResolvedValue('data:image/png;base64,fixture') }))
vi.mock('@/utils/openExternal', () => ({ isCompanionApp: () => false }))
vi.mock('@/composables/useDemoIntro', () => ({ IS_DEMO: false, DEMO_PASSWORD: '' }))
vi.mock('@/composables/useCompanionRelease', async () => {
  const { ref } = await import('vue')
  return { companionRelease: ref({ versionName: 'fixture', versionCode: 1 }), loadCompanionRelease: vi.fn().mockResolvedValue(undefined) }
})
vi.mock('@/stores/auth', () => ({ useAuthStore: () => ({ sessionClosed: false }) }))
vi.mock('@/stores/server', () => ({ useServerStore: () => ({}) }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))

describe('manual companion offer', () => {
  let wrapper: VueWrapper
  beforeEach(() => { vi.useFakeTimers(); localStorage.clear(); companionIntroRequested.value = false })
  afterEach(() => { wrapper?.unmount(); vi.useRealTimers() })
  function render() { wrapper = mount(CompanionIntroOverlay, { global: { stubs: { Teleport: true, Transition: true } } }) }

  async function pair() {
    const action = wrapper.findAll('button').find(b => b.text().includes("I've installed it"))
    await action!.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
  }

  it.each(['cancel', 'missing token'])('hides the QR and deep link after %s and allows a fresh attempt', async failure => {
    let allowed = false
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method !== 'auth.createDeviceToken') return {}
      if (allowed) return { token: 'fixture-token' }
      if (failure === 'cancel') throw new Error('Authorization cancelled')
      return {}
    })
    render(); openCompanionIntro(); await nextTick(); await pair()
    expect(wrapper.find('[alt="Companion app pairing QR code"]').exists()).toBe(false)
    expect(wrapper.find('a[href^="archipelago:"]').exists()).toBe(false)
    expect(wrapper.get('[role="alert"]').text()).toContain('Pairing did not complete')
    allowed = true
    await wrapper.findAll('button').find(b => b.text() === 'Authorize pairing')!.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wrapper.get('a[href^="archipelago:"]').attributes('href')).toContain('tok=fixture-token')
    await wrapper.findAll('button').find(b => b.text() === 'Back')!.trigger('click')
    allowed = false
    await pair()
    expect(wrapper.find('a[href^="archipelago:"]').exists()).toBe(false)
    expect(wrapper.find('[alt="Companion app pairing QR code"]').exists()).toBe(false)
  })

  it('discards a late token when the user leaves the pairing screen', async () => {
    let finish!: (result: { token: string }) => void
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'auth.createDeviceToken'
      ? new Promise(resolve => { finish = resolve }) : {})
    render(); openCompanionIntro(); await nextTick(); await pair()
    await wrapper.findAll('button').find(b => b.text() === 'Back')!.trigger('click')
    finish({ token: 'late-fixture-token' }); await vi.advanceTimersByTimeAsync(0)
    expect(wrapper.find('a[href^="archipelago:"]').exists()).toBe(false)
    expect(wrapper.html()).not.toContain('late-fixture-token')
  })

  it('does not cover Cloud or payment flows after login, regardless of elapsed time', async () => {
    render(); await nextTick(); await vi.advanceTimersByTimeAsync(15000)
    expect(wrapper.find('[aria-label="Close companion modal"]').exists()).toBe(false)
    expect(vi.getTimerCount()).toBe(0)
  })

  it('opens from the explicit dashboard action and stays closed after dismissal', async () => {
    render(); await nextTick()
    openCompanionIntro(); await nextTick()
    expect(wrapper.find('[aria-label="Close companion modal"]').exists()).toBe(true)
    await wrapper.get('[aria-label="Close companion modal"]').trigger('click')
    await vi.advanceTimersByTimeAsync(15000)
    expect(wrapper.find('[aria-label="Close companion modal"]').exists()).toBe(false)
  })
})
