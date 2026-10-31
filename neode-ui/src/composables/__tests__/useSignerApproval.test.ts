import { describe, expect, it, vi } from 'vitest'
import { defineComponent, h } from 'vue'
import { mount } from '@vue/test-utils'
import i18n from '@/i18n'
import { describeSignerError, signerErrorKey, useSignerApproval } from '../useSignerApproval'

type Finish = { status: 'pending' } | { status: 'approved' }
const t = (key: string) => i18n.global.t(key)

function setup(
  start: () => Promise<{ attempt_id: string; code: string }>,
  finish: (id: string, s: AbortSignal) => Promise<Finish>,
  opts: { totp?: () => boolean } = {},
) {
  let api!: ReturnType<typeof useSignerApproval<Finish>>
  const wrapper = mount(defineComponent({
    setup() {
      api = useSignerApproval<Finish>(start, finish, 'approved', opts)
      return () => h('div')
    },
  }), { global: { plugins: [i18n] } })
  return { api, wrapper }
}

const attempt = () => Promise.resolve({ attempt_id: 'a1', code: '4821' })

describe('useSignerApproval', () => {
  it('shows the code, polls while pending, then reports approval', async () => {
    const seen: Array<{ phase: string; code: string }> = []
    let api!: ReturnType<typeof useSignerApproval<Finish>>
    const finish = vi.fn(async (): Promise<Finish> => {
      seen.push({ phase: api.phase.value, code: api.code.value })
      return seen.length < 3 ? { status: 'pending' } : { status: 'approved' }
    })
    api = setup(attempt, finish).api

    const res = await api.run()

    // The code is on screen from the first poll onwards.
    expect(seen.every(s => s.phase === 'waiting' && s.code === '4821')).toBe(true)
    expect(res).toEqual({ status: 'approved' })
    expect(api.phase.value).toBe('approved')
    expect(finish).toHaveBeenCalledTimes(3)
  })

  it('fails with friendly copy when the signer denies', async () => {
    const { api } = setup(attempt, () => Promise.reject(new Error('linked signer denied the login')))
    expect(await api.run()).toBeNull()
    expect(api.phase.value).toBe('failed')
    expect(api.error.value).toBe('Your signer denied the login.')
    expect(api.rawError.value).toBe('linked signer denied the login')
    expect(api.code.value).toBe('')
  })

  it('fails when the attempt cannot start (offline signer)', async () => {
    const { api } = setup(() => Promise.reject(new Error('linked signer is offline')), vi.fn())
    await api.run()
    expect(api.phase.value).toBe('failed')
    expect(api.error.value).toBe("Your signer is offline. Check it's connected, or use your password.")
  })

  it('refuses an unexpected status rather than polling forever', async () => {
    const finish = vi.fn().mockResolvedValue({ status: 'weird' })
    const { api } = setup(attempt, finish)
    await api.run()
    expect(api.phase.value).toBe('failed')
    expect(finish).toHaveBeenCalledTimes(1)
  })

  it('stops polling when stopped or unmounted', async () => {
    let calls = 0
    const finish = (_id: string, signal: AbortSignal) => new Promise<Finish>((resolve) => {
      calls += 1
      signal.addEventListener('abort', () => resolve({ status: 'pending' }))
    })
    const { api, wrapper } = setup(attempt, finish)
    const run = api.run()
    await vi.waitFor(() => expect(calls).toBe(1))
    wrapper.unmount()
    expect(await run).toBeNull()
    expect(calls).toBe(1)
  })

  describe('cancelling while the signer is being asked', () => {
    function gated() {
      const polls: Array<(v: Finish | Error) => void> = []
      const finish = (_id: string, signal: AbortSignal) => new Promise<Finish>((resolve, reject) => {
        polls.push(v => (v instanceof Error ? reject(v) : resolve(v)))
        signal.addEventListener('abort', () => resolve({ status: 'pending' }))
      })
      return { polls, finish }
    }

    it('hides the prompt but keeps watching, and reports a late approval', async () => {
      const { polls, finish } = gated()
      const { api } = setup(attempt, finish)
      const run = api.run()
      await vi.waitFor(() => expect(polls).toHaveLength(1))

      api.cancel()
      expect(api.phase.value).toBe('idle')
      expect(api.code.value).toBe('')
      expect(api.waitingInBackground.value).toBe(true)

      polls[0]!({ status: 'pending' })
      await vi.waitFor(() => expect(polls).toHaveLength(2))
      expect(api.waitingInBackground.value).toBe(true)

      polls[1]!({ status: 'approved' })
      expect(await run).toBeNull()
      expect(api.waitingInBackground.value).toBe(false)
      expect(api.late.value).toEqual({ ok: true, result: { status: 'approved' } })
      expect(api.phase.value).toBe('idle')
    })

    it('reports how a cancelled attempt ended when it failed', async () => {
      const { polls, finish } = gated()
      const { api } = setup(attempt, finish)
      const run = api.run()
      await vi.waitFor(() => expect(polls).toHaveLength(1))
      api.cancel()
      polls[0]!(new Error('linked signer did not approve the login in time'))
      await run
      expect(api.late.value).toEqual({ ok: false, message: "Your signer didn't approve in time." })
      expect(api.error.value).toBe('')
      expect(api.waitingInBackground.value).toBe(false)
    })

    it('stop() really ends the watching', async () => {
      const { polls, finish } = gated()
      const { api } = setup(attempt, finish)
      const run = api.run()
      await vi.waitFor(() => expect(polls).toHaveLength(1))
      api.cancel()
      api.stop()
      expect(await run).toBeNull()
      expect(api.waitingInBackground.value).toBe(false)
      expect(api.late.value).toBeNull()
    })

    it('still watches when cancelled before the node has answered the start', async () => {
      const polls: Array<(v: Finish) => void> = []
      let release!: () => void
      const start = () => new Promise<{ attempt_id: string; code: string }>((r) => { release = () => r({ attempt_id: 'a1', code: '1111' }) })
      const finish = () => new Promise<Finish>((resolve) => { polls.push(resolve) })
      const { api } = setup(start, finish)
      const run = api.run()
      api.cancel()
      release()
      await vi.waitFor(() => expect(polls).toHaveLength(1))
      expect(api.code.value).toBe('')
      polls[0]!({ status: 'approved' })
      await run
      expect(api.late.value?.ok).toBe(true)
    })
  })
})

describe('signer error wording', () => {
  // The node's own fixed texts (signer_login.rs), each with the copy it must show.
  const cases: Array<[string, string, string]> = [
    ['NOT_ENABLED', 'linked signer login is not enabled on this node', 'notEnabled'],
    ['ALREADY_WAITING', 'linked signer login is busy: another login is waiting for approval. If your signer is asking right now, that request did not come from this page: deny it', 'busyLogin'],
    ['PAUSED', 'linked signer login is paused after recent attempts; log in with the password or try again in a few minutes', 'paused'],
    ['EXPIRED', 'linked signer did not approve the login in time', 'timeout'],
    ['GONE', 'Invalid signer login attempt: it is unknown, used or expired', 'gone'],
    ['OTHER_BROWSER', 'Invalid signer login attempt: it was started in another browser', 'otherBrowser'],
    ['PUBLIC_OFFLINE', 'linked signer is offline', 'offline'],
    ['PUBLIC_DENIED', 'linked signer denied the login', 'denied'],
    ['PUBLIC_TIMEOUT', 'linked signer did not answer in time', 'timeout'],
    ['PUBLIC_REFUSED', 'linked signer login was refused: the signed reply did not check out', 'refused'],
    ['PUBLIC_FAILED', 'linked signer login failed', 'failed'],
    ['ENROL_BUSY_LOGIN', 'linked signer is busy: a login is waiting for approval on it. If you did not start one, deny it on the signer, then try again', 'enrolBusyLogin'],
    ['ENROL_BUSY', 'linked signer is already waiting to approve an enrolment; approve or deny it on the signer first', 'enrolBusy'],
    ['ENROL_EXPIRED', 'linked signer did not approve the enrolment in time', 'enrolTimeout'],
  ]

  it.each(cases)('%s gets its own sentence-case copy', (_name, text, key) => {
    expect(signerErrorKey(text)).toBe(key)
    const shown = describeSignerError(new Error(text), t)
    expect(shown).toBe(t(`signer.errors.${key}`))
    expect(shown).not.toBe(text)
    expect(shown.charAt(0)).toBe(shown.charAt(0).toUpperCase())
  })

  it('keeps the enrolment-busy copy away from the login-busy warning', () => {
    const enrol = describeSignerError(new Error(cases.find(c => c[0] === 'ENROL_BUSY')![1]), t)
    const enrolLogin = describeSignerError(new Error(cases.find(c => c[0] === 'ENROL_BUSY_LOGIN')![1]), t)
    expect(enrol).toBe('Your signer is already handling a login or enrolment. Finish or deny that first.')
    expect(enrol).not.toContain("didn't come from this page")
    expect(enrolLogin).not.toContain("didn't come from this page")
    expect(describeSignerError(new Error(cases[1]![1]), t)).toBe(
      "A login is already waiting on your signer, and it didn't come from this page. If your signer is asking right now, deny it.",
    )
  })

  it('points a paused 2FA login to the authenticator code, not the password', () => {
    const paused = cases[2]![1]
    expect(describeSignerError(new Error(paused), t, { totp: true })).toMatch(/authenticator code/)
    expect(describeSignerError(new Error(paused), t)).toMatch(/Use your password/)
  })

  it('maps transport failures, and passes unknown text through', () => {
    expect(describeSignerError(new Error('HTTP 429: Too Many Requests'), t)).toMatch(/Too many attempts/)
    expect(describeSignerError(new Error('Request timeout'), t)).toMatch(/could not be reached/)
    expect(describeSignerError(new Error('Password Incorrect'), t)).toBe('Password Incorrect')
    expect(describeSignerError(new Error(''), t)).toBe(t('signer.errors.fallback'))
  })
})

describe('enrolment error wording', () => {
  const enrol = (text: string) => describeSignerError(new Error(text), t, { enrol: true })

  it('maps the signer\'s own error texts to enrolment copy', () => {
    expect(enrol('linked signer denied the request')).toBe('Your signer denied the enrolment.')
    expect(enrol('linked signer did not answer within 60 s')).toBe("Your signer didn't approve the enrolment in time.")
    expect(enrol('linked signer sent a bad response: nonsense')).toBe("Your signer's reply didn't check out. Check the signer, then try again.")
  })

  it('does not tell the owner to use their password when enrolling', () => {
    const offline = enrol('linked signer is offline (no reply from wss://relay.example)')
    expect(offline).toBe("Your signer is offline. Check it's connected, then try again.")
    expect(offline).not.toMatch(/password/i)
    expect(describeSignerError(new Error('linked signer is offline'), t)).toMatch(/use your password/)
  })

  it('never leaks the relay list', () => {
    expect(enrol('linked signer is offline (no reply from wss://private.example)')).not.toContain('wss://')
  })

  it('is used by the enrolment approval', async () => {
    let api!: ReturnType<typeof useSignerApproval<Finish>>
    mount(defineComponent({
      setup() {
        api = useSignerApproval<Finish>(
          () => Promise.reject(new Error('linked signer is offline (no reply from wss://x)')),
          vi.fn(), 'approved', { enrol: true },
        )
        return () => h('div')
      },
    }), { global: { plugins: [i18n] } })
    await api.run()
    expect(api.error.value).toBe("Your signer is offline. Check it's connected, then try again.")
  })
})
