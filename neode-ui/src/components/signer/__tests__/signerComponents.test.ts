import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('@/api/signer-login', () => ({
  signerApi: {
    linkBunker: vi.fn(),
    enrolStart: vi.fn(),
    enrolFinish: vi.fn(),
  },
}))

import i18n from '@/i18n'
import { signerApi } from '@/api/signer-login'
import SignerCodePrompt from '../SignerCodePrompt.vue'
import LinkSignerForm from '../LinkSignerForm.vue'
import ConnectSignerStep from '../ConnectSignerStep.vue'

const api = vi.mocked(signerApi)
const global = { plugins: [i18n] }
const enrolled = (quick: boolean) => ({
  status: 'enrolled' as const, identity_id: 'linked-1', pubkey: 'ab', added_at: 'now', approval_ms: quick ? 200 : 4000, quick_approval: quick,
})

function mountStep(password = 'hunter2hunter2') {
  return mount(ConnectSignerStep, { props: { password }, global })
}

async function link(w: ReturnType<typeof mountStep>) {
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

  it('explains the two approvals and defaults the name to "My signer"', () => {
    const w = mount(LinkSignerForm, { global })
    expect(w.text()).toContain('approve twice')
    expect((w.find('#link-signer-name').element as HTMLInputElement).value).toBe('My signer')
  })

  it('masks the signer link by default and keeps password managers away', () => {
    const w = mount(LinkSignerForm, { global })
    const input = w.find('#link-signer-uri')
    expect(input.attributes('type')).toBe('password')
    expect(input.attributes('autocomplete')).toBe('off')
    expect(input.attributes('spellcheck')).toBe('false')
    expect(input.attributes('name')).toBe('signer-link')
    expect(w.find('[data-testid="link-signer-reveal"]').text()).toBe('Show')
  })

  it('shows and hides the link with the toggle', async () => {
    const w = mount(LinkSignerForm, { global })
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
    await w.find('#link-signer-uri').setValue('https://example.com')
    expect(w.find('button[type="submit"]').attributes('disabled')).toBeDefined()
    await w.find('#link-signer-uri').setValue('bunker://abc?relay=wss://r')
    expect(w.find('button[type="submit"]').attributes('disabled')).toBeUndefined()
  })

  it('links, shows the waiting state, and emits the identity', async () => {
    let finish!: (v: { id: string; name: string }) => void
    api.linkBunker.mockReturnValue(new Promise(r => { finish = r }))
    const w = mount(LinkSignerForm, { global })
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
    await w.find('#link-signer-uri').setValue('bunker://abc')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(w.text()).toContain('did not answer in time')
    expect(w.emitted('linked')).toBeUndefined()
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
