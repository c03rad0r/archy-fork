// Drives one "approve on your signer" attempt: start it, show the code, poll
// until the signer answers. The same flow serves login and enrolment.
//
// Cancelling while the signer is being asked does not end the attempt on the
// node: the prompt may still be on the device, and an enrolment is saved the
// moment the owner presses approve. So `cancel` hides the prompt but keeps
// polling quietly until the attempt settles; the outcome lands in `late`.

import { onBeforeUnmount, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { SignerAttempt } from '@/api/signer-login'

export type ApprovalPhase = 'idle' | 'starting' | 'waiting' | 'approved' | 'failed'

export type LateOutcome<F> = { ok: true; result: F } | { ok: false; message: string }

/** The node gives up on an attempt after two minutes. */
const BACKGROUND_LIMIT_MS = 130_000

/** i18n key (under `signer.errors`) for each fixed message the node sends,
 *  or null for text we don't recognise, which is shown as it is. */
export function signerErrorKey(raw: string, opts: { totp?: boolean; enrol?: boolean } = {}): string | null {
  const m = raw.toLowerCase()
  if (m.includes('linked signer login is busy')) return 'busyLogin'
  if (m.includes('already waiting to approve an enrolment')) return 'enrolBusy'
  if (m.includes('linked signer is busy: a login is waiting')) return 'enrolBusyLogin'
  if (m.includes('did not approve the enrolment in time')) return 'enrolTimeout'
  if (m.includes('did not approve the login in time') || m.includes('did not answer in time')) return 'timeout'
  // The enrolment path passes the signer's own error texts through (RemoteSignerError).
  if (m.includes('linked signer did not answer within')) return 'enrolTimeout'
  if (m.includes('linked signer denied the request')) return 'enrolDenied'
  if (m.includes('linked signer sent a bad response')) return 'enrolRefused'
  if (m.includes('linked signer is offline')) return opts.enrol ? 'enrolOffline' : 'offline'
  if (m.includes('denied the login')) return 'denied'
  if (m.includes('login was refused')) return 'refused'
  if (m.includes('login is paused')) return opts.totp ? 'pausedTotp' : 'paused'
  if (m.includes('login is not enabled')) return 'notEnabled'
  if (m.includes('unknown, used or expired')) return 'gone'
  if (m.includes('started in another browser')) return 'otherBrowser'
  if (m === 'linked signer login failed') return 'failed'
  if (/429|too many/.test(m)) return 'rateLimited'
  if (/502|503|bad gateway|timeout|fetch|network/.test(m)) return 'network'
  return null
}

export function describeSignerError(
  err: unknown,
  t: (key: string) => string,
  opts: { totp?: boolean; enrol?: boolean } = {},
): string {
  const msg = err instanceof Error ? err.message : ''
  const key = signerErrorKey(msg, opts)
  if (key) return t(`signer.errors.${key}`)
  return msg || t('signer.errors.fallback')
}

export function useSignerApproval<F extends { status: string }>(
  start: () => Promise<SignerAttempt>,
  finish: (attemptId: string, signal: AbortSignal) => Promise<F>,
  doneStatus: F['status'],
  /** `totp` says whether the node is asking for a 2FA code, which changes the pause advice. */
  opts: {
    totp?: () => boolean
    /** An enrolment, whose errors carry the signer's own texts. */
    enrol?: boolean
    /** Called as soon as the node has started the attempt. */
    onStarted?: () => void
  } = {},
) {
  const { t } = useI18n()
  const phase = ref<ApprovalPhase>('idle')
  const code = ref('')
  const error = ref('')
  /** The node's own text for the failure, for logic that must not depend on wording. */
  const rawError = ref('')
  const result = ref<F | null>(null)
  /** True once the code has been on screen. */
  const reachedWaiting = ref(false)
  /** Cancelled, but the node may still be asking the signer. */
  const waitingInBackground = ref(false)
  /** How an attempt that was cancelled in the end settled. */
  const late = ref<LateOutcome<F> | null>(null)
  let controller: AbortController | null = null
  let silent = false

  /** Leave for good: stop polling. Nothing more will be reported. */
  function stop() {
    controller?.abort()
    controller = null
    silent = false
    waitingInBackground.value = false
  }

  /** Hide the prompt but keep watching until the attempt settles. */
  function cancel() {
    if (phase.value !== 'waiting' && phase.value !== 'starting') return
    silent = true
    waitingInBackground.value = true
    phase.value = 'idle'
    code.value = ''
  }

  async function run(): Promise<F | null> {
    stop()
    const mine = new AbortController()
    controller = mine
    phase.value = 'starting'
    code.value = ''
    error.value = ''
    rawError.value = ''
    result.value = null
    late.value = null
    reachedWaiting.value = false
    const deadline = Date.now() + BACKGROUND_LIMIT_MS
    const settle = (outcome: LateOutcome<F>) => {
      late.value = outcome
      waitingInBackground.value = false
      silent = false
    }
    try {
      const attempt = await start()
      if (mine.signal.aborted) return null
      opts.onStarted?.()
      if (!silent) {
        code.value = attempt.code
        phase.value = 'waiting'
        reachedWaiting.value = true
      }
      while (!mine.signal.aborted) {
        if (silent && Date.now() > deadline) {
          waitingInBackground.value = false
          silent = false
          return null
        }
        const res = await finish(attempt.attempt_id, mine.signal)
        if (mine.signal.aborted) return null
        if (res.status === doneStatus) {
          if (silent) {
            settle({ ok: true, result: res })
            return null
          }
          result.value = res
          phase.value = 'approved'
          return res
        }
        if (res.status !== 'pending') throw new Error(t('signer.errors.unexpected'))
      }
      return null
    } catch (err) {
      if (mine.signal.aborted) return null
      const message = describeSignerError(err, t, { totp: opts.totp?.(), enrol: opts.enrol })
      if (silent) {
        settle({ ok: false, message })
        return null
      }
      rawError.value = err instanceof Error ? err.message : ''
      error.value = message
      phase.value = 'failed'
      code.value = ''
      return null
    } finally {
      if (controller === mine) controller = null
    }
  }

  /** Forget everything, including any attempt still being watched. */
  function reset() {
    stop()
    phase.value = 'idle'
    code.value = ''
    error.value = ''
    rawError.value = ''
    result.value = null
    late.value = null
    reachedWaiting.value = false
  }

  onBeforeUnmount(stop)

  return { phase, code, error, rawError, result, reachedWaiting, waitingInBackground, late, run, cancel, stop, reset }
}
