import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('@/api/signer-login', () => ({
  PAIRING_LIFETIME_MS: 5 * 60 * 1000,
  NoPairingRelayError: class NoPairingRelayError extends Error {},
  signerApi: {
    linkBunker: vi.fn(),
    linkNostrconnectStart: vi.fn(),
    linkNostrconnectFinish: vi.fn(),
    enrolStart: vi.fn(),
    enrolFinish: vi.fn(),
  },
}))

vi.mock('qrcode', () => ({ default: { toDataURL: vi.fn().mockResolvedValue('data:image/png;base64,QR') } }))
vi.mock('@/views/web5/utils', () => ({ safeClipboardWrite: vi.fn().mockResolvedValue(undefined) }))

import i18n from '@/i18n'
import QRCode from 'qrcode'
import { safeClipboardWrite } from '@/views/web5/utils'
import { NoPairingRelayError, signerApi } from '@/api/signer-login'
import SignerCodePrompt from '../SignerCodePrompt.vue'
import LinkSignerForm from '../LinkSignerForm.vue'
import ConnectSignerStep from '../ConnectSignerStep.vue'
import LinkedSignerLoginOffer from '../LinkedSignerLoginOffer.vue'

const api = vi.mocked(signerApi)
const global = { plugins: [i18n] }
const enrolled = (quick: boolean) => ({
  status: 'enrolled' as const, identity_id: 'linked-1', pubkey: 'ab', added_at: 'now', approval_ms: quick ? 200 : 4000, quick_approval: quick,
})

function mountStep(password = 'hunter2hunter2') {
  return mount(ConnectSignerStep, { props: { password }, global })
}

async function toPaste(w: { find: ReturnType<typeof mountStep>['find'] }) {
  await w.find('[data-testid="link-signer-mode-paste"]').trigger('click')
}

async function link(w: ReturnType<typeof mountStep>) {
  await toPaste(w)
  await w.find('#link-signer-uri').setValue('bunker://abc')
  await w.find('form').trigger('submit')
  await flushPromises()
}

describe('SignerCodePrompt', () => {
  it('tells the owner to check the code and to deny anything they did not start', () => {
    const text = mount(SignerCodePrompt, { props: { code: '4821' }, global }).text()
    expect(text).toContain('Check your signer shows')
    expect(text).toContain('4821')
    expect(text).toContain('then approve')
    expect(text).toContain('about a minute')
    expect(text).toMatch(/did not start this, deny it/)
  })
})

describe('LinkSignerForm', () => {
  beforeEach(() => vi.clearAllMocks())

  it('explains the two approvals and defaults the name to "My signer"', async () => {
    const w = mount(LinkSignerForm, { global })
    await toPaste(w)
    expect(w.text()).toContain('approve twice')
    expect((w.find('#link-signer-name').element as HTMLInputElement).value).toBe('My signer')
  })

  it('masks the signer link by default and keeps password managers away', async () => {
    const w = mount(LinkSignerForm, { global })
    await toPaste(w)
    const input = w.find('#link-signer-uri')
    expect(input.attributes('type')).toBe('password')
    expect(input.attributes('autocomplete')).toBe('off')
    expect(input.attributes('spellcheck')).toBe('false')
    expect(input.attributes('name')).toBe('signer-link')
    expect(w.find('[data-testid="link-signer-reveal"]').text()).toBe('Show')
  })

  it('shows and hides the link with the toggle', async () => {
    const w = mount(LinkSignerForm, { global })
    await toPaste(w)
    await w.find('#link-signer-uri').setValue('bunker://abc')
    await w.find('[data-testid="link-signer-reveal"]').trigger('click')
    expect(w.find('#link-signer-uri').attributes('type')).toBe('text')
    expect(w.find('[data-testid="link-signer-reveal"]').text()).toBe('Hide')
    expect(w.find('[data-testid="link-signer-reveal"]').attributes('aria-label')).toBe('Hide')
    await w.find('[data-testid="link-signer-reveal"]').trigger('click')
    expect(w.find('#link-signer-uri').attributes('type')).toBe('password')
  })

  it('still links a pasted link while it is masked, then clears and re-masks the field', async () => {
    api.linkBunker.mockResolvedValue({ id: 'linked-1', name: 'My signer' })
    const w = mount(LinkSignerForm, { global })
    await toPaste(w)
    const input = w.find('#link-signer-uri')
    await input.setValue('bunker://secret?relay=wss://r&secret=abc')
    await w.find('[data-testid="link-signer-reveal"]').trigger('click')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(api.linkBunker).toHaveBeenCalledWith('bunker://secret?relay=wss://r&secret=abc', 'My signer')
    expect((input.element as HTMLInputElement).value).toBe('')
    expect(input.attributes('type')).toBe('password')
  })

  it('only submits a bunker:// link', async () => {
    const w = mount(LinkSignerForm, { global })
    await toPaste(w)
    await w.find('#link-signer-uri').setValue('https://example.com')
    expect(w.find('button[type="submit"]').attributes('disabled')).toBeDefined()
    await w.find('#link-signer-uri').setValue('bunker://abc?relay=wss://r')
    expect(w.find('button[type="submit"]').attributes('disabled')).toBeUndefined()
  })

  it('links, shows the waiting state, and emits the identity', async () => {
    let finish!: (v: { id: string; name: string }) => void
    api.linkBunker.mockReturnValue(new Promise(r => { finish = r }))
    const w = mount(LinkSignerForm, { global })
    await toPaste(w)
    await w.find('#link-signer-uri').setValue('bunker://abc')
    await w.find('form').trigger('submit')
    expect(api.linkBunker).toHaveBeenCalledWith('bunker://abc', 'My signer')
    expect(w.find('[data-testid="link-signer-waiting"]').exists()).toBe(true)
    finish({ id: 'linked-1', name: 'My signer' })
    await flushPromises()
    expect(w.emitted('linked')?.[0]).toEqual([{ id: 'linked-1', name: 'My signer' }])
    expect(w.find('[data-testid="link-signer-waiting"]').exists()).toBe(false)
  })

  it('shows a clear message when the signer does not answer', async () => {
    api.linkBunker.mockRejectedValue(new Error('Request timeout'))
    const w = mount(LinkSignerForm, { global })
    await toPaste(w)
    await w.find('#link-signer-uri').setValue('bunker://abc')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(w.text()).toContain('did not answer in time')
    expect(w.emitted('linked')).toBeUndefined()
  })
})

describe('LinkSignerForm, scanning a code', () => {
  const identity = { id: 'linked-1', name: 'My signer' }
  const pairing = { pairing_id: 'p1', uri: 'nostrconnect://abcd?relay=wss%3A%2F%2Fr&secret=s3cret' }

  beforeEach(() => {
    vi.clearAllMocks()
    vi.useFakeTimers()
  })
  afterEach(() => vi.useRealTimers())

  async function show(w: ReturnType<typeof mount>) {
    await w.find('[data-testid="link-signer-scan-form"]').trigger('submit')
    await flushPromises()
  }

  it('opens on the scan way, with the name defaulted and nothing started', () => {
    const w = mount(LinkSignerForm, { global })
    expect(w.find('[data-testid="link-signer-mode-scan"]').attributes('aria-selected')).toBe('true')
    expect(w.find('[data-testid="link-signer-scan-form"]').exists()).toBe(true)
    expect(w.find('#link-signer-uri').exists()).toBe(false)
    expect((w.find('#link-signer-name').element as HTMLInputElement).value).toBe('My signer')
    expect(api.linkNostrconnectStart).not.toHaveBeenCalled()
  })

  it('starts with the name, then shows the QR code, a Copy button and the masked link', async () => {
    api.linkNostrconnectStart.mockResolvedValue(pairing)
    api.linkNostrconnectFinish.mockReturnValue(new Promise(() => {}))
    const w = mount(LinkSignerForm, { global })
    await w.find('#link-signer-name').setValue('  Phone ')
    await show(w)

    expect(api.linkNostrconnectStart).toHaveBeenCalledWith('Phone')
    expect(QRCode.toDataURL).toHaveBeenCalledWith(pairing.uri, expect.objectContaining({ width: 240 }))
    expect(w.find('[data-testid="link-signer-qr"]').attributes('src')).toBe('data:image/png;base64,QR')
    expect(w.text()).toContain('choose to connect an app and scan this code')
    expect(w.text()).toContain('Waiting for your signer to connect')
    const input = w.find('#link-signer-pair-uri')
    expect(input.attributes('type')).toBe('password')
    expect((input.element as HTMLInputElement).value).toBe(pairing.uri)
    await w.find('[data-testid="link-signer-pair-reveal"]').trigger('click')
    expect(w.find('#link-signer-pair-uri').attributes('type')).toBe('text')

    await w.find('[data-testid="link-signer-copy"]').trigger('click')
    expect(safeClipboardWrite).toHaveBeenCalledWith(pairing.uri)
    expect(w.find('[data-testid="link-signer-copy"]').text()).toBe('Copied')
  })

  it('polls every 1.5 s until the signer connects, then emits the identity', async () => {
    api.linkNostrconnectStart.mockResolvedValue(pairing)
    api.linkNostrconnectFinish
      .mockResolvedValueOnce({ status: 'pending' })
      .mockResolvedValueOnce({ status: 'pending' })
      .mockResolvedValueOnce({ status: 'linked', identity })
    const w = mount(LinkSignerForm, { global })
    await show(w)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(1)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledWith('p1', expect.any(AbortSignal))

    await vi.advanceTimersByTimeAsync(1499)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(1500)

    expect(w.emitted('linked')?.[0]).toEqual([identity])
    expect(w.find('[data-testid="link-signer-pairing"]').exists()).toBe(false)
    await vi.advanceTimersByTimeAsync(10_000)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(3)
  })

  it('stops polling when the form is closed', async () => {
    api.linkNostrconnectStart.mockResolvedValue(pairing)
    api.linkNostrconnectFinish.mockResolvedValue({ status: 'pending' })
    const w = mount(LinkSignerForm, { global })
    await show(w)
    await vi.advanceTimersByTimeAsync(1500)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(2)
    w.unmount()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(2)
  })

  it('stops polling when the owner cancels or switches to pasting', async () => {
    api.linkNostrconnectStart.mockResolvedValue(pairing)
    api.linkNostrconnectFinish.mockResolvedValue({ status: 'pending' })
    const w = mount(LinkSignerForm, { global })
    await show(w)
    await w.find('[data-testid="link-signer-pair-cancel"]').trigger('click')
    expect(w.find('[data-testid="link-signer-scan-form"]').exists()).toBe(true)
    await vi.advanceTimersByTimeAsync(10_000)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(1)

    await show(w)
    await toPaste(w)
    await vi.advanceTimersByTimeAsync(10_000)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(2)
    expect(w.find('#link-signer-uri').exists()).toBe(true)
  })

  it('says the code has expired after five minutes, and offers a new one', async () => {
    api.linkNostrconnectStart.mockResolvedValue(pairing)
    api.linkNostrconnectFinish.mockResolvedValue({ status: 'pending' })
    const w = mount(LinkSignerForm, { global })
    await show(w)
    await vi.advanceTimersByTimeAsync(5 * 60 * 1000)
    expect(w.find('[data-testid="link-signer-pair-error"]').text()).toContain('expired')
    expect(w.find('[data-testid="link-signer-qr"]').exists()).toBe(false)
    const polls = api.linkNostrconnectFinish.mock.calls.length
    await vi.advanceTimersByTimeAsync(10_000)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(polls)

    await w.find('[data-testid="link-signer-new-code"]').trigger('click')
    await flushPromises()
    expect(api.linkNostrconnectStart).toHaveBeenCalledTimes(2)
    expect(w.find('[data-testid="link-signer-qr"]').exists()).toBe(true)
  })

  it('shows the node\'s reason when the signer is refused, and stops', async () => {
    api.linkNostrconnectStart.mockResolvedValue(pairing)
    api.linkNostrconnectFinish.mockRejectedValue(new Error('linked signer denied the request'))
    const w = mount(LinkSignerForm, { global })
    await show(w)
    await vi.advanceTimersByTimeAsync(1500 * 2)
    expect(w.find('[data-testid="link-signer-pair-error"]').text()).toBe('linked signer denied the request')
    await vi.advanceTimersByTimeAsync(10_000)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(3)
  })

  it('keeps waiting through a slow poll', async () => {
    api.linkNostrconnectStart.mockResolvedValue(pairing)
    api.linkNostrconnectFinish
      .mockRejectedValueOnce(new Error('Request timeout'))
      .mockResolvedValueOnce({ status: 'linked', identity })
    const w = mount(LinkSignerForm, { global })
    await show(w)
    await vi.advanceTimersByTimeAsync(1500)
    expect(w.emitted('linked')?.[0]).toEqual([identity])
  })

  it('explains when no public relay is configured', async () => {
    api.linkNostrconnectStart.mockRejectedValue(new NoPairingRelayError())
    const w = mount(LinkSignerForm, { global })
    await show(w)
    expect(w.find('[data-testid="link-signer-mode-paste"]').attributes('aria-selected')).toBe('true')
    expect(w.find('#link-signer-uri').exists()).toBe(true)
    expect(w.text()).toContain('no public relay')
  })

  it('stays on the scan way after other start failures', async () => {
    api.linkNostrconnectStart.mockRejectedValue(new Error('boom'))
    const w = mount(LinkSignerForm, { global })
    await show(w)
    expect(w.find('[data-testid="link-signer-scan-form"]').exists()).toBe(true)
    expect(w.find('[data-testid="link-signer-pair-error"]').text()).toBe('boom')
  })

  it('tolerates two failed polls in a row, but not three', async () => {
    api.linkNostrconnectStart.mockResolvedValue(pairing)
    api.linkNostrconnectFinish
      .mockRejectedValueOnce(new Error('network'))
      .mockRejectedValueOnce(new Error('network'))
      .mockResolvedValueOnce({ status: 'pending' })
      .mockRejectedValue(new Error('network'))
    const w = mount(LinkSignerForm, { global })
    await show(w)
    await vi.advanceTimersByTimeAsync(1500 * 2)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(3)
    expect(w.find('[data-testid="link-signer-qr"]').exists()).toBe(true)
    await vi.advanceTimersByTimeAsync(1500 * 3)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(6)
    expect(w.find('[data-testid="link-signer-pair-error"]').text()).toBe('network')
    await vi.advanceTimersByTimeAsync(10_000)
    expect(api.linkNostrconnectFinish).toHaveBeenCalledTimes(6)
  })

  it('asks once more when the time is up, and links if the signer got in at the last moment', async () => {
    api.linkNostrconnectStart.mockResolvedValue(pairing)
    api.linkNostrconnectFinish.mockResolvedValue({ status: 'pending' })
    const w = mount(LinkSignerForm, { global })
    await show(w)
    await vi.advanceTimersByTimeAsync(5 * 60 * 1000 - 1)
    api.linkNostrconnectFinish.mockResolvedValue({ status: 'linked', identity })
    const before = api.linkNostrconnectFinish.mock.calls.length
    await vi.advanceTimersByTimeAsync(1)
    expect(api.linkNostrconnectFinish.mock.calls.length).toBe(before + 1)
    expect(w.emitted('linked')?.[0]).toEqual([identity])
    expect(w.find('[data-testid="link-signer-pair-error"]').exists()).toBe(false)
  })

  it('does not start a second pairing while one is being set up', async () => {
    let resolve!: (v: typeof pairing) => void
    api.linkNostrconnectStart.mockReturnValue(new Promise(r => { resolve = r }))
    api.linkNostrconnectFinish.mockReturnValue(new Promise(() => {}))
    const w = mount(LinkSignerForm, { global })
    await w.find('[data-testid="link-signer-scan-form"]').trigger('submit')
    await w.find('[data-testid="link-signer-scan-form"]').trigger('submit')
    expect(api.linkNostrconnectStart).toHaveBeenCalledTimes(1)
    resolve(pairing)
    await flushPromises()
    expect(w.find('[data-testid="link-signer-qr"]').exists()).toBe(true)
  })
})

describe('LinkedSignerLoginOffer', () => {
  beforeEach(() => vi.clearAllMocks())
  const identity = { id: 'linked-9', name: 'Phone' }

  it('offers login, and "Not now" closes', async () => {
    const w = mount(LinkedSignerLoginOffer, { props: { identity }, global })
    expect(w.text()).toContain('Phone is linked')
    await w.find('[data-testid="linked-signer-not-now"]').trigger('click')
    expect(w.emitted('close')).toHaveLength(1)
    expect(api.enrolStart).not.toHaveBeenCalled()
  })

  it('enrols the new identity with the password', async () => {
    api.enrolStart.mockResolvedValue({ attempt_id: 'e1', code: '0042' })
    api.enrolFinish.mockResolvedValue(enrolled(false))
    const w = mount(LinkedSignerLoginOffer, { props: { identity }, global })
    await w.find('[data-testid="use-signer-to-log-in"]').trigger('click')
    await w.find('#offer-signer-password').setValue('hunter2hunter2')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(api.enrolStart).toHaveBeenCalledWith('linked-9', 'hunter2hunter2')
    expect(w.find('[data-testid="signer-enrolled"]').exists()).toBe(true)
    await w.find('[data-testid="linked-signer-offer-close"]').trigger('click')
    expect(w.emitted('close')).toHaveLength(1)
  })

  it('goes back to the password form when the node refuses before asking the signer', async () => {
    api.enrolStart.mockRejectedValue(new Error('Password Incorrect'))
    const w = mount(LinkedSignerLoginOffer, { props: { identity }, global })
    await w.find('[data-testid="use-signer-to-log-in"]').trigger('click')
    await w.find('#offer-signer-password').setValue('wrong')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(w.find('#offer-signer-password').exists()).toBe(true)
    expect(w.text()).toContain('Password Incorrect')
  })
})

describe('ConnectSignerStep', () => {
  beforeEach(() => vi.clearAllMocks())

  it('always offers to skip, and skipping emits done', async () => {
    const w = mountStep()
    const skip = w.find('[data-testid="connect-signer-continue"]')
    expect(skip.text()).toBe('Skip for now')
    await skip.trigger('click')
    expect(w.emitted('done')).toHaveLength(1)
  })

  it('links, then enrols with the password and the linked identity', async () => {
    api.linkBunker.mockResolvedValue({ id: 'linked-1', name: 'My signer' })
    api.enrolStart.mockResolvedValue({ attempt_id: 'e1', code: '0042' })
    api.enrolFinish.mockResolvedValue(enrolled(false))
    const w = mountStep()
    await link(w)

    expect(api.enrolStart).toHaveBeenCalledWith('linked-1', 'hunter2hunter2')
    expect(w.find('[data-testid="signer-enrolled"]').exists()).toBe(true)
    expect(w.find('[data-testid="connect-signer-continue"]').text()).toBe('Continue')
    expect(w.find('[data-testid="quick-approval-warning"]').exists()).toBe(false)
  })

  it('shows the code while the signer decides', async () => {
    api.linkBunker.mockResolvedValue({ id: 'linked-1', name: 'My signer' })
    api.enrolStart.mockResolvedValue({ attempt_id: 'e1', code: '0042' })
    api.enrolFinish.mockReturnValue(new Promise(() => {}))
    const w = mountStep('pw')
    await link(w)
    expect(w.find('[data-testid="signer-code"]').text()).toBe('0042')
    expect(w.text()).toContain('deny it')
    expect(w.find('[data-testid="connect-signer-continue"]').text()).toBe('Skip for now')
  })

  it('warns when the signer approved faster than a person could press', async () => {
    api.linkBunker.mockResolvedValue({ id: 'linked-1', name: 'My signer' })
    api.enrolStart.mockResolvedValue({ attempt_id: 'e1', code: '0042' })
    api.enrolFinish.mockResolvedValue(enrolled(true))
    const w = mountStep('pw')
    await link(w)
    expect(w.find('[data-testid="quick-approval-warning"]').text()).toBe(
      'That came back faster than a person could press. This signer may approve logins automatically, which makes signer login only as strong as that signer.',
    )
  })

  it('offers another go when enrolment fails, in friendly words, and still lets the owner skip', async () => {
    api.linkBunker.mockResolvedValue({ id: 'linked-1', name: 'My signer' })
    api.enrolStart.mockRejectedValue(new Error('linked signer is offline'))
    const w = mountStep('pw')
    await link(w)
    expect(w.text()).toContain("Your signer is offline. Check it's connected, then try again.")
    expect(w.find('[role="alert"]').text()).not.toMatch(/password/i)
    expect(w.text()).not.toContain('linked signer is offline')
    expect(w.text()).toContain('Try again')
    expect(w.find('[data-testid="connect-signer-continue"]').text()).toBe('Skip for now')
  })

  it('words an enrolment that is already waiting without the login-busy warning', async () => {
    api.linkBunker.mockResolvedValue({ id: 'linked-1', name: 'My signer' })
    api.enrolStart.mockRejectedValue(new Error('linked signer is already waiting to approve an enrolment; approve or deny it on the signer first'))
    const w = mountStep('pw')
    await link(w)
    expect(w.text()).toContain('Your signer is already handling a login or enrolment. Finish or deny that first.')
    expect(w.text()).not.toContain("didn't come from this page")
  })

  describe('skipping while the signer is being asked', () => {
    async function waiting() {
      api.linkBunker.mockResolvedValue({ id: 'linked-1', name: 'My signer' })
      api.enrolStart.mockResolvedValue({ attempt_id: 'e1', code: '0042' })
      const polls: Array<(v: unknown) => void> = []
      api.enrolFinish.mockImplementation(() => new Promise((resolve) => { polls.push(resolve) }) as never)
      const w = mountStep('pw')
      await link(w)
      return { w, polls }
    }

    it('first says the signer may still be asking, and does not leave yet', async () => {
      const { w } = await waiting()
      await w.find('[data-testid="connect-signer-continue"]').trigger('click')
      expect(w.emitted('done')).toBeUndefined()
      expect(w.find('[data-testid="signer-code"]').exists()).toBe(false)
      expect(w.find('[data-testid="signer-still-asking"]').text()).toContain('Your signer may still be asking. Deny it there.')
      expect(w.find('[data-testid="connect-signer-continue"]').text()).toBe('Continue to the dashboard')
    })

    it('keeps polling and shows a late enrolment, with the quick-approval warning', async () => {
      const { w, polls } = await waiting()
      await w.find('[data-testid="connect-signer-continue"]').trigger('click')
      polls[0]!({ status: 'pending' })
      await flushPromises()
      expect(polls).toHaveLength(2)
      polls[1]!(enrolled(true))
      await flushPromises()

      expect(w.find('[data-testid="signer-enrolled"]').exists()).toBe(true)
      expect(w.find('[data-testid="quick-approval-warning"]').exists()).toBe(true)
      expect(w.find('[data-testid="signer-still-asking"]').exists()).toBe(false)
      expect(w.find('[data-testid="connect-signer-continue"]').text()).toBe('Continue')
    })

    it('a second press leaves', async () => {
      const { w } = await waiting()
      await w.find('[data-testid="connect-signer-continue"]').trigger('click')
      await w.find('[data-testid="connect-signer-continue"]').trigger('click')
      expect(w.emitted('done')).toHaveLength(1)
    })
  })
})
