import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import i18n from '@/i18n'
import { defineComponent, h } from 'vue'

const completeSigner = vi.hoisted(() => vi.fn().mockResolvedValue(undefined))
const store = vi.hoisted(() => ({
  beginSignerLogin: vi.fn(() => completeSigner),
  login: vi.fn(),
  completeLoginAfterTotp: vi.fn().mockResolvedValue(undefined),
  logout: vi.fn(),
}))
const replaceMock = vi.hoisted(() => vi.fn().mockResolvedValue(undefined))
const pushMock = vi.hoisted(() => vi.fn().mockResolvedValue(undefined))

vi.mock('@/stores/app', () => ({ useAppStore: () => store }))
vi.mock('@/api/rpc-client', () => ({
  rpcClient: { call: vi.fn(), loginTotp: vi.fn(), loginBackup: vi.fn() },
}))
vi.mock('@/api/signer-login', async (orig) => ({
  ...(await orig<typeof import('@/api/signer-login')>()),
  signerApi: {
    loginAvailable: vi.fn(),
    loginStart: vi.fn(),
    loginFinish: vi.fn(),
    linkBunker: vi.fn(),
    enrolStart: vi.fn(),
    enrolFinish: vi.fn(),
  },
}))
vi.mock('@/composables/useLoginSounds', () => ({
  resumeAudioContext: vi.fn(), startSynthwave: vi.fn(), stopSynthwave: vi.fn(),
  playPop: vi.fn(), playLoginSuccessWhoosh: vi.fn(),
}))
vi.mock('@/components/AnimatedLogo.vue', () => ({
  default: defineComponent({ name: 'AnimatedLogo', render: () => h('div') }),
}))
vi.mock('vue-router', () => ({
  useRouter: () => ({ push: pushMock, replace: replaceMock }),
  useRoute: () => ({ query: {} }),
  createRouter: vi.fn(),
  createWebHistory: vi.fn(),
}))
vi.mock('../../router', () => ({ isLocalRedirect: () => true }))
vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, status: 200, json: () => Promise.resolve({}) }))

import Login from '../Login.vue'
import { rpcClient } from '@/api/rpc-client'
import { signerApi } from '@/api/signer-login'
import { useToast } from '@/composables/useToast'

const rpc = vi.mocked(rpcClient)
const api = vi.mocked(signerApi)

function mountLogin() {
  return mount(Login, { global: { plugins: [createPinia(), i18n], stubs: { Transition: true } } })
}

function setupProbe(isSetup: boolean) {
  rpc.call.mockImplementation(async (opts: { method: string }) => {
    if (opts.method === 'auth.isSetup') return isSetup
    return null
  })
}

describe('Login with a signer', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    store.completeLoginAfterTotp.mockResolvedValue(undefined)
    replaceMock.mockResolvedValue(undefined)
    setupProbe(true)
    api.loginAvailable.mockResolvedValue(false)
  })
  afterEach(() => vi.useRealTimers())

  it('preserves dashboard access and gives a persistent retry action when setup cannot set SSH password', async () => {
    rpc.call.mockImplementation(async (opts: { method: string }) => {
      if (opts.method === 'auth.isSetup') return false
      if (opts.method === 'auth.isInstallerPasswordPending') return false
      if (opts.method === 'auth.setup') return { success: true, ssh_updated: false }
      return { message: 'pong' }
    })
    store.login.mockResolvedValue(undefined)
    const w = mountLogin()
    await flushPromises()
    await w.get('#setup-password').setValue('Owner password 123!')
    await w.get('#setup-confirm-password').setValue('Owner password 123!')
    await w.get('#setup-confirm-password').trigger('keydown.enter')
    await flushPromises()
    expect(store.login).toHaveBeenCalledWith('Owner password 123!')
    const notices = useToast().toasts.value
    const notice = notices[notices.length - 1]
    expect(notice?.message).toContain('SSH password could not be set')
    expect(notice?.action?.label).toBe('Password settings')
    expect(notice?.variant).toBe('error')
    notice?.action?.onClick()
    expect(pushMock).toHaveBeenCalledWith('/dashboard/settings')
    w.unmount()
  })

  it('shows no signer button unless the node says a signer is enrolled', async () => {
    const w = mountLogin()
    await flushPromises()
    expect(w.find('[data-testid="signer-login"]').exists()).toBe(false)
    expect(w.find('#login-password').exists()).toBe(true)
  })

  it('treats a failed availability check as "no signer"', async () => {
    api.loginAvailable.mockRejectedValue(new Error('nope'))
    const w = mountLogin()
    await flushPromises()
    expect(w.find('[data-testid="signer-login"]').exists()).toBe(false)
    expect(w.find('#login-password').exists()).toBe(true)
  })

  it('offers the signer below the password Login button', async () => {
    api.loginAvailable.mockResolvedValue(true)
    const w = mountLogin()
    await flushPromises()
    const btn = w.find('[data-testid="signer-login-button"]')
    expect(btn.text()).toBe('Log in with your signer')
    expect(w.find('#login-password').exists()).toBe(true)
    const html = w.html()
    expect(html.indexOf('login-password')).toBeLessThan(html.indexOf('password-login-button'))
    expect(html.indexOf('password-login-button')).toBeLessThan(html.indexOf('signer-login-button'))
  })

  it('shows the code and the safety copy while waiting', async () => {
    api.loginAvailable.mockResolvedValue(true)
    api.loginStart.mockResolvedValue({ attempt_id: 'a1', code: '4821' })
    api.loginFinish.mockReturnValue(new Promise(() => {}))
    const w = mountLogin()
    await flushPromises()
    await w.find('[data-testid="signer-login-button"]').trigger('click')
    await flushPromises()

    expect(w.find('[data-testid="signer-code"]').text()).toBe('4821')
    expect(w.text()).toContain('Check your signer shows')
    expect(w.text()).toContain('deny it')
    expect(w.find('[data-testid="signer-login-button"]').exists()).toBe(false)
  })

  describe('cancelling while the signer is being asked', () => {
    function gated() {
      const polls: Array<(v: unknown) => void> = []
      const fails: Array<(e: Error) => void> = []
      api.loginAvailable.mockResolvedValue(true)
      api.loginStart.mockResolvedValue({ attempt_id: 'a1', code: '4821' })
      api.loginFinish.mockImplementation(() => new Promise((resolve, reject) => {
        polls.push(resolve)
        fails.push(reject)
      }) as never)
      return { polls, fails }
    }

    async function startAndCancel() {
      const g = gated()
      const w = mountLogin()
      await flushPromises()
      await w.find('[data-testid="signer-login-button"]').trigger('click')
      await flushPromises()
      await w.find('[data-testid="signer-cancel"]').trigger('click')
      await flushPromises()
      return { w, ...g }
    }

    it('says the signer may still be asking, and does not offer another start yet', async () => {
      const { w } = await startAndCancel()
      expect(w.find('[data-testid="signer-code"]').exists()).toBe(false)
      expect(w.find('[data-testid="signer-still-asking"]').text()).toContain('Your signer may still be asking. Deny it there.')
      expect(w.find('[data-testid="signer-login-button"]').attributes('disabled')).toBeDefined()
      expect(w.find('#login-password').exists()).toBe(true)
    })

    it('lets the owner try again once the attempt has settled, without a busy refusal', async () => {
      const { w, fails } = await startAndCancel()
      fails[0]!(new Error('linked signer did not approve the login in time'))
      await flushPromises()
      expect(w.find('[data-testid="signer-still-asking"]').exists()).toBe(false)
      expect(w.find('[data-testid="signer-login-button"]').attributes('disabled')).toBeUndefined()
      // The quiet settle is not reported as an error.
      expect(w.find('[role="alert"]').exists()).toBe(false)
    })

    it('shows a late approval as a notice and does not navigate', async () => {
      const { w, polls } = await startAndCancel()
      polls[0]!({ status: 'approved' })
      await flushPromises()
      expect(w.find('[data-testid="signer-late-approved"]').text()).toContain('approved the login you cancelled')
      expect(completeSigner).not.toHaveBeenCalled()
      expect(replaceMock).not.toHaveBeenCalled()
    })

    it('offers to sign this browser out, which logs out and does not navigate', async () => {
      const { w, polls } = await startAndCancel()
      polls[0]!({ status: 'approved' })
      await flushPromises()
      await w.find('[data-testid="signer-late-signout"]').trigger('click')
      await flushPromises()
      expect(store.logout).toHaveBeenCalledTimes(1)
      expect(replaceMock).not.toHaveBeenCalled()
      expect(w.find('[data-testid="signer-late-approved"]').exists()).toBe(false)
    })

    it('continues to the dashboard only when the owner chooses to', async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true })
      const { w, polls } = await startAndCancel()
      polls[0]!({ status: 'approved' })
      await flushPromises()
      await w.find('[data-testid="signer-late-continue"]').trigger('click')
      await vi.advanceTimersByTimeAsync(700)
      await flushPromises()
      expect(completeSigner).toHaveBeenCalledTimes(1)
      expect(replaceMock).toHaveBeenCalledWith('/dashboard')
    })
  })

  it('on approval behaves like a password login: session established, then the redirect', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    api.loginAvailable.mockResolvedValue(true)
    api.loginStart.mockResolvedValue({ attempt_id: 'a1', code: '4821' })
    api.loginFinish
      .mockResolvedValueOnce({ status: 'pending' })
      .mockResolvedValueOnce({ status: 'approved' })
    const w = mountLogin()
    await flushPromises()
    await w.find('[data-testid="signer-login-button"]').trigger('click')
    await flushPromises()
    await vi.advanceTimersByTimeAsync(700)
    await flushPromises()

    expect(api.loginFinish).toHaveBeenCalledTimes(2)
    expect(completeSigner).toHaveBeenCalledTimes(1)
    expect(replaceMock).toHaveBeenCalledWith('/dashboard')
  })

  it('remembers when start returned, not when the login finished, as this browser\'s own signer login', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    localStorage.clear()
    api.loginAvailable.mockResolvedValue(true)
    api.loginStart.mockResolvedValue({ attempt_id: 'a1', code: '4821' })
    api.loginFinish.mockResolvedValue({ status: 'approved' })
    const startedNear = Math.floor(Date.now() / 1000)
    const w = mountLogin()
    await flushPromises()
    await w.find('[data-testid="signer-login-button"]').trigger('click')
    await flushPromises()
    await vi.advanceTimersByTimeAsync(700)
    await flushPromises()
    const rec = JSON.parse(localStorage.getItem('archipelago:signer-login:v1') ?? '{}')
    expect(rec.starts).toHaveLength(1)
    expect(Math.abs(rec.starts[0] - startedNear)).toBeLessThanOrEqual(2)
  })

  it.each([
    ['linked signer is offline', "Your signer is offline. Check it's connected, or use your password."],
    ['linked signer denied the login', 'Your signer denied the login.'],
    ['linked signer did not answer in time', "Your signer didn't approve in time."],
    ['linked signer did not approve the login in time', "Your signer didn't approve in time."],
    ['linked signer login was refused: the signed reply did not check out', "Your signer's reply didn't check out. Use your password, and check the signer."],
    ['linked signer login failed', 'Signer login failed. Use your password.'],
  ])('shows friendly copy for a failure and lets the owner retry: %s', async (message, shown) => {
    api.loginAvailable.mockResolvedValue(true)
    api.loginStart.mockResolvedValue({ attempt_id: 'a1', code: '4821' })
    api.loginFinish.mockRejectedValue(new Error(message))
    const w = mountLogin()
    await flushPromises()
    await w.find('[data-testid="signer-login-button"]').trigger('click')
    await flushPromises()

    expect(w.find('[role="alert"]').text()).toBe(shown)
    expect(w.find('[data-testid="signer-code"]').exists()).toBe(false)
    expect(w.find('[data-testid="signer-login-button"]').exists()).toBe(true)
    expect(completeSigner).not.toHaveBeenCalled()
  })

  it('words the busy refusal as a warning, never an invitation to wait and press', async () => {
    api.loginAvailable.mockResolvedValue(true)
    api.loginStart.mockRejectedValue(new Error('linked signer login is busy: another login is waiting for approval. If your signer is asking right now, that request did not come from this page: deny it'))
    const w = mountLogin()
    await flushPromises()
    await w.find('[data-testid="signer-login-button"]').trigger('click')
    await flushPromises()
    expect(w.find('[role="alert"]').text()).toBe(
      "A login is already waiting on your signer, and it didn't come from this page. If your signer is asking right now, deny it.",
    )
  })

  it('hides the signer button on a port the node will not accept prompts from', async () => {
    api.loginAvailable.mockResolvedValue(true)
    const orig = window.location
    Object.defineProperty(window, 'location', { value: { ...orig, port: '8080', hostname: '192.0.2.10' }, writable: true, configurable: true })
    try {
      const w = mountLogin()
      await flushPromises()
      expect(api.loginAvailable).not.toHaveBeenCalled()
      expect(w.find('[data-testid="signer-login"]').exists()).toBe(false)
      expect(w.find('#login-password').exists()).toBe(true)
    } finally {
      Object.defineProperty(window, 'location', { value: orig, writable: true, configurable: true })
    }
  })

  it('shows the paused refusal without a code', async () => {
    api.loginAvailable.mockResolvedValue(true)
    api.loginStart.mockRejectedValue(new Error('linked signer login is paused after recent attempts; log in with the password or try again in a few minutes'))
    const w = mountLogin()
    await flushPromises()
    await w.find('[data-testid="signer-login-button"]').trigger('click')
    await flushPromises()
    expect(w.find('[role="alert"]').text()).toBe('Signer login is paused after recent attempts. Use your password; logging in with it clears the pause.')
    expect(w.find('[data-testid="signer-code"]').exists()).toBe(false)
  })
})

describe('Login on a 2FA node', () => {
  async function toTotpStep(signer: boolean) {
    store.login.mockResolvedValue(signer ? { requires_totp: true, signer: true } : { requires_totp: true })
    const w = mountLogin()
    await flushPromises()
    await w.find('#login-password').setValue('correct horse')
    await w.find('#login-password').trigger('keydown.enter')
    await flushPromises()
    return w
  }

  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    store.completeLoginAfterTotp.mockResolvedValue(undefined)
    replaceMock.mockResolvedValue(undefined)
    setupProbe(true)
    api.loginAvailable.mockResolvedValue(false)
  })

  it('does not offer the signer up front, only at the code step when the password answer says so', async () => {
    const w = await toTotpStep(true)
    expect(api.loginAvailable).toHaveBeenCalledTimes(1)
    expect(w.find('[data-testid="totp-signer"]').exists()).toBe(true)
    expect(w.find('[data-testid="signer-login-button"]').text()).toBe('Approve on your signer instead')
    expect(w.find('input[autocomplete="one-time-code"]').exists()).toBe(true)
  })

  it('offers nothing extra when no signer is enrolled', async () => {
    const w = await toTotpStep(false)
    expect(w.find('[data-testid="totp-signer"]').exists()).toBe(false)
  })

  it('approving on the signer completes the login, as the TOTP code would', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    api.loginStart.mockResolvedValue({ attempt_id: 'a1', code: '7310' })
    api.loginFinish.mockResolvedValue({ status: 'approved' })
    const w = await toTotpStep(true)
    await w.find('[data-testid="signer-login-button"]').trigger('click')
    await flushPromises()
    await vi.advanceTimersByTimeAsync(700)
    await flushPromises()
    expect(completeSigner).toHaveBeenCalledTimes(1)
    expect(replaceMock).toHaveBeenCalledWith('/dashboard')
    vi.useRealTimers()
  })

  it('points a paused 2FA login to the authenticator code', async () => {
    api.loginStart.mockRejectedValue(new Error('linked signer login is paused after recent attempts; log in with the password or try again in a few minutes'))
    const w = await toTotpStep(true)
    await w.find('[data-testid="signer-login-button"]').trigger('click')
    await flushPromises()
    expect(w.find('[role="alert"]').text()).toBe('Signer login is paused after recent attempts. Use your authenticator code instead.')
    expect(w.find('input[autocomplete="one-time-code"]').exists()).toBe(true)
  })

  it('returns to the password step when the pending session lapsed during the press', async () => {
    api.loginStart.mockResolvedValue({ attempt_id: 'a1', code: '7310' })
    api.loginFinish.mockRejectedValue(new Error('Session expired. Please log in with your password again.'))
    const w = await toTotpStep(true)
    await w.find('[data-testid="signer-login-button"]').trigger('click')
    await flushPromises()
    expect(w.find('#login-password').exists()).toBe(true)
    expect(w.find('[role="alert"]').text()).toContain('Session expired')
  })
})

describe('Setup then connect a signer', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    replaceMock.mockResolvedValue(undefined)
    setupProbe(false)
    store.login.mockResolvedValue({})
  })

  async function finishSetup() {
    const w = mountLogin()
    await flushPromises()
    await w.find('#setup-password').setValue('a long password')
    await w.find('#setup-confirm-password').setValue('a long password')
    await w.find('#setup-confirm-password').trigger('keydown.enter')
    await flushPromises()
    return w
  }

  it('pauses on an optional "Connect a signer" step with skip visible, instead of redirecting', async () => {
    const w = await finishSetup()
    expect(w.find('[data-testid="connect-signer-step"]').exists()).toBe(true)
    expect(w.find('[data-testid="connect-signer-continue"]').text()).toBe('Skip for now')
    expect(replaceMock).not.toHaveBeenCalled()
  })

  it('skips the step on a port the node will not accept signer prompts from', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const orig = window.location
    Object.defineProperty(window, 'location', { value: { ...orig, port: '8080', hostname: '192.0.2.10' }, writable: true, configurable: true })
    try {
      const w = mountLogin()
      await flushPromises()
      await w.find('#setup-password').setValue('a long password')
      await w.find('#setup-confirm-password').setValue('a long password')
      await w.find('#setup-confirm-password').trigger('keydown.enter')
      await flushPromises()
      await vi.advanceTimersByTimeAsync(700)
      expect(w.find('[data-testid="connect-signer-step"]').exists()).toBe(false)
      expect(replaceMock).toHaveBeenCalledWith('/dashboard')
    } finally {
      Object.defineProperty(window, 'location', { value: orig, writable: true, configurable: true })
    }
  })

  it('skipping carries on to the dashboard', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const w = await finishSetup()
    await w.find('[data-testid="connect-signer-continue"]').trigger('click')
    await vi.advanceTimersByTimeAsync(700)
    await flushPromises()
    expect(replaceMock).toHaveBeenCalledWith('/dashboard')
    expect(w.find('[data-testid="connect-signer-step"]').exists()).toBe(false)
    vi.useRealTimers()
  })

  it('enrols with the password just set', async () => {
    api.linkBunker.mockResolvedValue({ id: 'linked-1', name: 'My signer' })
    api.enrolStart.mockResolvedValue({ attempt_id: 'e1', code: '0042' })
    api.enrolFinish.mockReturnValue(new Promise(() => {}))
    const w = await finishSetup()
    await w.find('[data-testid="link-signer-mode-paste"]').trigger('click')
    await w.find('#link-signer-uri').setValue('bunker://abc')
    await w.find('[data-testid="link-signer-paste-form"]').trigger('submit')
    await flushPromises()
    expect(api.enrolStart).toHaveBeenCalledWith('linked-1', 'a long password')
    expect(w.find('[data-testid="signer-code"]').text()).toBe('0042')
  })
})
