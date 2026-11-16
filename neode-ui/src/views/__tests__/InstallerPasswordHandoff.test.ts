import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { createPinia, disposePinia, setActivePinia } from 'pinia'
import { flushPromises, shallowMount } from '@vue/test-utils'
import Login from '../Login.vue'
import OnboardingDone from '../OnboardingDone.vue'
import { rpcClient } from '@/api/rpc-client'

const login = vi.hoisted(() => vi.fn(async () => ({})))
const replace = vi.fn(async () => {})
const push = vi.fn(async () => {})
vi.mock('@/api/rpc-client', () => ({
  rpcClient: {
    call: vi.fn(), login: vi.fn(async () => ({})), logout: vi.fn(async () => {}),
  },
}))
vi.mock('vue-router', () => ({ useRouter: () => ({ replace, push }), useRoute: () => ({ query: {} }) }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
vi.mock('@/router', () => ({ isLocalRedirect: () => true }))
vi.mock('@/stores/app', () => ({ useAppStore: () => ({ login, logout: vi.fn() }) }))
vi.mock('@/stores/loginTransition', () => ({ useLoginTransitionStore: () => ({ setJustLoggedIn: vi.fn(), setJustCompletedOnboarding: vi.fn() }) }))
vi.mock('@/composables/useLoginSounds', () => ({ resumeAudioContext: vi.fn(), startSynthwave: vi.fn(), stopSynthwave: vi.fn(), playLoginSuccessWhoosh: vi.fn(), playPop: vi.fn() }))
vi.mock('@/composables/useNavSounds', () => ({ playNavSound: vi.fn() }))
vi.mock('@/composables/useDemoIntro', () => ({ IS_DEMO: false, DEMO_PASSWORD: '', clearDemoIntroSeen: vi.fn() }))
vi.mock('@/composables/useAudioPlayer', () => ({ useAudioPlayer: () => ({ stop: vi.fn() }) }))

let pinia: ReturnType<typeof createPinia>
beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
  sessionStorage.clear()
  pinia = createPinia()
  setActivePinia(pinia)
  vi.stubGlobal('fetch', vi.fn(async () => ({ status: 200 })))
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }: { method: string }) => {
    if (method === 'auth.isSetup') return false
    if (method === 'auth.isInstallerPasswordPending') return true
    if (method === 'fips.status') return { key_present: false }
    return true
  })
})
afterEach(() => { disposePinia(pinia); vi.unstubAllGlobals(); vi.useRealTimers() })

it('shows installer login, claims the existing password, and offers signer setup', async () => {
  const wrapper = shallowMount(Login, { global: { plugins: [pinia], stubs: { PasswordRevealInput: false } } })
  await flushPromises()
  expect(wrapper.find('#setup-password').exists()).toBe(false)
  expect(wrapper.find('#login-password').exists()).toBe(true)
  expect(wrapper.text()).toContain('password you chose during installation')
  await wrapper.find('#login-password').setValue('Unique-Owner-123!')
  await wrapper.find('[data-testid="password-login-button"]').trigger('click')
  await flushPromises()
  expect(login).toHaveBeenCalledExactlyOnceWith('Unique-Owner-123!')
  expect(localStorage.getItem('neode_onboarding_complete')).toBe('1')
  expect(wrapper.findComponent({ name: 'ConnectSignerStep' }).exists()).toBe(true)
  expect(replace).not.toHaveBeenCalled()
  wrapper.unmount()
})

it('keeps ordinary fresh-node setup when no installer verifier exists', async () => {
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }: { method: string }) => {
    if (method === 'auth.isSetup' || method === 'auth.isInstallerPasswordPending') return false
    return true
  })
  const wrapper = shallowMount(Login, { global: { plugins: [pinia], stubs: { PasswordRevealInput: false } } })
  await flushPromises()
  expect(wrapper.find('#setup-password').exists()).toBe(true)
  expect(wrapper.find('#login-password').exists()).toBe(false)
  expect(wrapper.text()).not.toContain('password you chose during installation')
  wrapper.unmount()
})

it('keeps existing configured nodes on normal login without probing installer state', async () => {
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }: { method: string }) => {
    if (method === 'auth.isSetup') return true
    if (method === 'auth.isInstallerPasswordPending') throw new Error('unexpected installer probe')
    return true
  })
  const wrapper = shallowMount(Login, { global: { plugins: [pinia], stubs: { PasswordRevealInput: false } } })
  await flushPromises()
  expect(wrapper.find('#login-password').exists()).toBe(true)
  expect(wrapper.find('#setup-password').exists()).toBe(false)
  expect(wrapper.text()).not.toContain('password you chose during installation')
  expect(vi.mocked(rpcClient.call).mock.calls.some(([request]) => request.method === 'auth.isInstallerPasswordPending')).toBe(false)
  wrapper.unmount()
})

it('does not show the setup form when the pending-state probe fails', async () => {
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }: { method: string }) => {
    if (method === 'auth.isSetup') return false
    if (method === 'auth.isInstallerPasswordPending') throw new Error('backend unavailable')
    return true
  })
  const wrapper = shallowMount(Login, { global: { plugins: [pinia], stubs: { PasswordRevealInput: false } } })
  await flushPromises()
  expect(wrapper.find('#setup-password').exists()).toBe(false)
  expect(wrapper.find('#login-password').exists()).toBe(true)
  wrapper.unmount()
})

it.each([
  [true, 'Log In', 'Use your installation password'],
  [false, 'Set Password', "You'll create your node password next"],
])('onboarding completion routes pending=%s to %s', async (pending, label, hint) => {
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }: { method: string }) =>
    method === 'auth.isInstallerPasswordPending' ? pending : { key_present: false })
  const wrapper = shallowMount(OnboardingDone, { global: { plugins: [pinia] } })
  await flushPromises()
  expect(wrapper.find('button').text()).toBe(label)
  expect(wrapper.text()).toContain(hint)
  await wrapper.find('button').trigger('click')
  expect(push).toHaveBeenCalledWith('/login')
  wrapper.unmount()
})

it('keeps onboarding continuation available when installer-state probe errors', async () => {
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }: { method: string }) => {
    if (method === 'auth.isInstallerPasswordPending') throw new Error('backend warming')
    return { key_present: false }
  })
  const wrapper = shallowMount(OnboardingDone, { global: { plugins: [pinia] } })
  await flushPromises()
  expect(wrapper.find('button').text()).toBe('Continue')
  await wrapper.find('button').trigger('click')
  expect(push).toHaveBeenCalledWith('/login')
  wrapper.unmount()
})
