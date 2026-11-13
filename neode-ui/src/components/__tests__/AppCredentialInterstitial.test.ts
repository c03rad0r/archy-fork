import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { reactive } from 'vue'
import AppCredentialInterstitial from '../AppCredentialInterstitial.vue'
import { fetchPackageCredentials } from '@/api/packageCredentials'
import { useAuthStore } from '@/stores/auth'

const { launch } = vi.hoisted(() => ({ launch: { current: null as any } }))
vi.mock('@/stores/appLauncher', () => ({ useAppLauncherStore: () => launch.current }))
vi.mock('@/api/packageCredentials', () => ({ fetchPackageCredentials: vi.fn() }))
const modal = {
  props: ['show', 'title'], emits: ['close'],
  template: '<div v-if="show" role="dialog"><button aria-label="Close" @click="$emit(\'close\')">Close</button><slot/><slot name="footer"/></div>',
}
beforeEach(() => {
  setActivePinia(createPinia())
  vi.clearAllMocks()
  launch.current = reactive({
    credentialPrompt: { show: true, appId: 'filebrowser', title: 'File Browser login' },
    cancelCredentialLaunch: vi.fn(() => { launch.current.credentialPrompt.show = false }),
    continueCredentialLaunch: vi.fn(() => { launch.current.credentialPrompt.show = false }),
  })
  vi.mocked(fetchPackageCredentials).mockResolvedValue({ credentials: [{ label: 'Username', value: 'fixture-user' }] })
})
function render() { return mount(AppCredentialInterstitial, { global: { stubs: { BaseModal: modal } } }) }
function button(wrapper: ReturnType<typeof render>, text: string) { return wrapper.findAll('button').find(item => item.text() === text)! }

describe('managed app login interstitial', () => {
  it('continues the requested launch when this app has no managed credentials', async () => {
    vi.mocked(fetchPackageCredentials).mockResolvedValueOnce({ credentials: [] })
    const wrapper = render()
    await flushPromises()
    expect(launch.current.continueCredentialLaunch).toHaveBeenCalledTimes(1)
    expect(wrapper.find('[role="dialog"]').exists()).toBe(false)
    wrapper.unmount()
  })
  it('loads copyable credentials directly and continues without another reveal step', async () => {
    const wrapper = render()
    await flushPromises()
    expect(wrapper.find('[role="dialog"]').exists()).toBe(true)
    expect(wrapper.get('input').element.value).toBe('fixture-user')
    expect(fetchPackageCredentials).toHaveBeenCalledTimes(1)
    expect(wrapper.text()).not.toContain('Show login details')
    await button(wrapper, 'Continue to app').trigger('click')
    expect(launch.current.continueCredentialLaunch).toHaveBeenCalledTimes(1)
    expect(wrapper.find('input').exists()).toBe(false)
    wrapper.unmount()
  })
  it.each(['Close', 'Cancel', 'logout'])('clears details without launching on %s', async reason => {
    const wrapper = render()
    await flushPromises()
    if (reason === 'logout') { useAuthStore().sessionClosed = true; await flushPromises() }
    else await button(wrapper, reason).trigger('click')
    expect(launch.current.cancelCredentialLaunch).toHaveBeenCalledTimes(1)
    expect(launch.current.continueCredentialLaunch).not.toHaveBeenCalled()
    expect(wrapper.find('input').exists()).toBe(false)
    wrapper.unmount()
  })
  it('allows continuing while credentials are unavailable and aborts the read', async () => {
    vi.mocked(fetchPackageCredentials).mockImplementationOnce(() => new Promise(() => {}))
    const wrapper = render()
    await flushPromises()
    const signal = vi.mocked(fetchPackageCredentials).mock.calls[0]![1]!.signal!
    expect(wrapper.text()).toContain('Loading login details')
    await button(wrapper, 'Continue to app').trigger('click')
    expect(signal.aborted).toBe(true)
    expect(launch.current.continueCredentialLaunch).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })
})
