import { beforeEach, afterEach, it, expect, vi } from 'vitest'
import { createPinia, setActivePinia, disposePinia } from 'pinia'
import { shallowMount, flushPromises } from '@vue/test-utils'
import Login from '../Login.vue'
import { useAuthStore } from '@/stores/auth'
import { rpcClient } from '@/api/rpc-client'
import { clearAppLaunchPolicy, resumeAppLaunchPolicy, ensureAppLaunchPolicy } from '../discover/curatedApps'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { login: vi.fn(async () => ({ requires_totp: true })), loginTotp: vi.fn(async () => ({})), loginBackup: vi.fn(async () => ({})), logout: vi.fn(async () => {}), call: vi.fn(async () => true) } }))
vi.mock('@/stores/app', () => ({ useAppStore: () => useAuthStore() }))
vi.mock('@/stores/sync', () => ({ useSyncStore: () => ({ initializeData: async () => {}, connectWebSocket: async () => {}, resetOnLogout: () => {} }) }))
vi.mock('@/stores/resources', () => ({ useResourcesStore: () => ({ clearAll: () => {} }) }))
vi.mock('@/composables/useAudioPlayer', () => ({ useAudioPlayer: () => ({ stop: () => {} }) }))
vi.mock('@/router', () => ({ isLocalRedirect: () => true }))
vi.mock('vue-router', () => ({ useRouter: () => ({ replace: vi.fn(async () => {}), push: vi.fn(async () => {}) }), useRoute: () => ({ query: {} }) }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (s: string) => s }) }))
vi.mock('@/stores/loginTransition', () => ({ useLoginTransitionStore: () => ({ setJustLoggedIn: vi.fn(), setJustCompletedOnboarding: vi.fn() }) }))
vi.mock('@/composables/useLoginSounds', () => ({ resumeAudioContext: vi.fn(), startSynthwave: vi.fn(), stopSynthwave: vi.fn(), playLoginSuccessWhoosh: vi.fn(), playPop: vi.fn() }))
vi.mock('@/composables/useDemoIntro', () => ({ IS_DEMO: false, DEMO_PASSWORD: '', clearDemoIntroSeen: vi.fn() }))
let pinia: ReturnType<typeof createPinia>, auth: ReturnType<typeof useAuthStore>
let wrapper: ReturnType<typeof shallowMount>
function deferred() { let resolve!: (v: any) => void; const promise = new Promise<any>(r => { resolve = r }); return { promise, resolve } }
beforeEach(async () => {
  vi.clearAllMocks(); localStorage.clear(); sessionStorage.clear()
  pinia = createPinia(); setActivePinia(pinia); auth = useAuthStore()
  clearAppLaunchPolicy(); resumeAppLaunchPolicy()
  vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, status: 200, json: async () => ({ apps: {} }) })))
  wrapper = shallowMount(Login, { global: { plugins: [pinia], stubs: { PasswordRevealInput: false } } }); await flushPromises()
})
afterEach(() => { wrapper.unmount(); disposePinia(pinia); clearAppLaunchPolicy(); resumeAppLaunchPolicy(); vi.unstubAllGlobals(); vi.useRealTimers() })
it('does not adopt a signer approval after logout or a replacement attempt', async () => {
  const old = auth.beginSignerLogin()
  await auth.logout()
  await expect(old()).rejects.toThrow('superseded')
  expect(auth.isAuthenticated).toBe(false)
  const superseded = auth.beginSignerLogin()
  const fresh = auth.beginSignerLogin()
  await expect(superseded()).rejects.toThrow('superseded')
  await fresh()
  expect(auth.isAuthenticated).toBe(true)
})
it('requires an authenticated cookie and fences logout during the signer session probe', async () => {
  const complete = auth.beginSignerLogin()
  const probe = deferred()
  vi.mocked(rpcClient.call).mockReturnValueOnce(probe.promise)
  const pending = complete().catch(error => error)
  await auth.logout()
  probe.resolve('fixture-node')
  expect((await pending).message).toContain('superseded')
  expect(auth.isAuthenticated).toBe(false)
  expect(localStorage.getItem('neode-auth')).toBeNull()
  const refused = auth.beginSignerLogin()
  vi.mocked(rpcClient.call).mockRejectedValueOnce(new Error('Unauthorized'))
  await expect(refused()).rejects.toThrow('Unauthorized')
  expect(auth.isAuthenticated).toBe(false)
})
it.each([false, true])('actual Login callback cannot consume fresh post-logout challenge (backup=%s)', async backup => {
  await auth.login('old')
  const old = deferred()
  const verify = backup ? vi.mocked(rpcClient.loginBackup) : vi.mocked(rpcClient.loginTotp)
  verify.mockReturnValueOnce(old.promise)
  const state = (wrapper.vm as any).$.setupState
  state.totpCode = 'old-code'; state.useBackupCode = backup
  const pending = state.handleTotpVerify()
  expect(verify).toHaveBeenCalledWith('old-code')
  await auth.logout(); await auth.login('fresh-partial')
  expect(auth.sessionClosed).toBe(true); expect(await ensureAppLaunchPolicy()).toBe(false)
  old.resolve({}); await pending
  expect(auth.sessionClosed).toBe(true)
  expect(auth.isAuthenticated).toBe(false)
  expect(localStorage.getItem('neode-auth')).toBeNull()
  expect(await ensureAppLaunchPolicy()).toBe(false)
  // Rejection must not consume the fresh challenge: complete it via the same caller.
  vi.useFakeTimers(); state.totpCode = 'fresh-code'
  const fresh = state.handleTotpVerify(); await flushPromises(); await vi.runAllTimersAsync(); await fresh
  expect(auth.isAuthenticated).toBe(true); expect(auth.sessionClosed).toBe(false)
  expect(localStorage.getItem('neode-auth')).toBe('true'); expect(await ensureAppLaunchPolicy()).toBe(true)
})

it('setup reveals each field independently and explains a mismatched confirmation', async () => {
  const state = (wrapper.vm as any).$.setupState
  state.serverReady = true; state.isSetupMode = true; state.isSetup = false
  state.installerPasswordPending = false; state.serverChecking = false
  await flushPromises()
  const password = wrapper.get('#setup-password')
  const confirmation = wrapper.get('#setup-confirm-password')
  await password.setValue('example-password')
  await confirmation.setValue('example-typo')
  expect(confirmation.attributes('aria-invalid')).toBe('true')
  expect(wrapper.get('#setup-password-mismatch').text()).toBe('login.errorMismatch')
  await wrapper.get('button[aria-label="Show password"]').trigger('click')
  expect(password.attributes('type')).toBe('text')
  expect(confirmation.attributes('type')).toBe('password')
  expect(rpcClient.login).not.toHaveBeenCalled()
  await confirmation.setValue('example-password')
  expect(wrapper.find('#setup-password-mismatch').exists()).toBe(false)
  expect(confirmation.attributes('aria-invalid')).toBe('false')
})
