import { ref } from 'vue'
import { rpcClient } from '@/api/rpc-client'

interface Transaction {
  id: string
  release_identity: string
  version: string
  phase: string
}
interface Attempt {
  identity: string
  version: string
  id: string | null
  previous: string | null
  deadline: number
}

const active = ['queued', 'preparing', 'prepared', 'installing', 'verifying']
const recovery = ['recovery-requested', 'recovering', 'restored-pending-start', 'restored', 'aborted']
const key = 'archy.application-update-attempt.v1'
const observeFor = 5 * 60_000
const identityPattern = /^[0-9a-f]{64}$/

async function readTransaction() {
  const result = await rpcClient.call<{ application_transaction?: Transaction | null }>({
    method: 'update.status', maxRetries: 1, timeout: 5000,
  })
  return result.application_transaction
}

export function useApplicationUpdate() {
  const message = ref('')
  const unresolved = ref(false)
  const watching = ref(false)
  const committed = ref(false)
  const observedTransaction = ref<Transaction | null>(null)
  let current: Attempt | null = null
  let generation = 0
  let disposed = false
  let timer: ReturnType<typeof setTimeout> | undefined

  function save(value: Attempt | null) {
    current = value
    unresolved.value = Boolean(value)
    try {
      if (value) sessionStorage.setItem(key, JSON.stringify(value))
      else sessionStorage.removeItem(key)
    } catch { /* In-memory tracking still works when session storage is unavailable. */ }
  }

  function stop() {
    generation++
    clearTimeout(timer)
    watching.value = false
  }

  function finish(text: string, didCommit = false) {
    committed.value = didCommit
    stop()
    save(null)
    message.value = text
  }

  function observe(attempt: Attempt, transaction: Transaction | null | undefined) {
    if (!transaction || !attempt.identity || transaction.release_identity !== attempt.identity ||
        transaction.version !== attempt.version || typeof transaction.id !== 'string' || !transaction.id ||
        transaction.id === attempt.previous || (attempt.id && transaction.id !== attempt.id)) return
    if (![...active, ...recovery, 'committed'].includes(transaction.phase)) return
    observedTransaction.value = transaction
    if (!attempt.id) {
      attempt.id = transaction.id
      save(attempt)
    }
    if (transaction.phase === 'committed') {
      finish('Application update committed. Check OS and running-kernel status separately.', true)
    } else if (recovery.includes(transaction.phase)) {
      finish('Application update entered recovery (' + transaction.phase + '). Review recovery status before trying again.')
    } else {
      message.value = 'Application update: ' + transaction.phase + '.'
    }
  }

  function watch(attempt: Attempt) {
    stop()
    const run = generation
    watching.value = true
    async function poll() {
      if (generation !== run) return
      if (Date.now() >= attempt.deadline) {
        stop()
        message.value = 'Application update outcome is unconfirmed. Check status again before taking further action.'
        return
      }
      try {
        const transaction = await readTransaction()
        if (generation === run) observe(attempt, transaction)
      } catch { /* A restarting backend can temporarily be unreachable. */ }
      if (generation === run) timer = setTimeout(poll, 2000)
    }
    timer = setTimeout(poll, 0)
  }

  function resume() {
    try {
      const raw = sessionStorage.getItem(key)
      if (!raw) return
      const a = JSON.parse(raw) as Attempt
      if (!a || typeof a.identity !== 'string' || (a.identity && !identityPattern.test(a.identity)) ||
          typeof a.version !== 'string' || !Number.isFinite(a.deadline) ||
          !(a.id === null || typeof a.id === 'string') || !(a.previous === null || typeof a.previous === 'string')) return
      save(a)
      message.value = 'Checking the previously submitted application update.'
      watch(a)
    } catch { /* Invalid or unavailable local session storage. */ }
  }

  function recheck() {
    if (!current || watching.value) return
    current.deadline = Date.now() + observeFor
    save(current)
    watch(current)
  }

  async function submit(version: string, identity?: string) {
    if (current || watching.value) return
    if (identity !== undefined && !identityPattern.test(identity)) {
      message.value = 'Invalid application release identity. Check for updates again.'
      return
    }
    committed.value = false
    observedTransaction.value = null
    const attempt: Attempt = { version, identity: identity || '', id: null, previous: null, deadline: Date.now() + observeFor }
    // Hold the local lock across the preflight so a second click cannot dispatch.
    current = attempt
    unresolved.value = true
    const before = generation
    if (identity) {
      try {
        const prior = await readTransaction()
        if (generation !== before) return
        if (prior?.release_identity === identity && prior.version === version && prior.id) {
          if (prior.phase === 'committed') {
            finish('This application release is already committed. Check OS and running-kernel status separately.', true)
            return
          }
          if (active.includes(prior.phase)) {
            observe(attempt, prior)
            watch(attempt)
            return
          }
          attempt.previous = prior.id
          save(attempt)
        }
      } catch {
        if (generation === before) finish('Could not verify the current application transaction. Check status before submitting.')
        return
      }
    }
    save(attempt)
    message.value = 'Application update submitted. Waiting for the node to confirm its outcome.'
    watch(attempt)
    try {
      const reply = await rpcClient.call<{ accepted?: boolean; transaction_kind?: string }>({ method: 'update.apply', params: identity ? { release_identity: identity } : {},
        timeout: 300_000, maxRetries: 1 })
      if (!disposed && current === attempt && reply?.accepted && reply.transaction_kind === 'protected') {
        finish('Protected update accepted. Follow workspace activation and OS status below.')
      }
    } catch (error) {
      if (disposed || current !== attempt || attempt.id) return
      const text = error instanceof Error ? error.message : String(error)
      // The owner can persist its pointer after the HTTP handler stopped waiting.
      // These parsed RPC replies are as ambiguous as a lost transport response.
      if (/already running|submission was not acknowledged by the owner|independent public update submission refused; installed pair not acknowledged|public update owner status unavailable/i.test(text)) return
      if (error instanceof Error && (error.name === 'RpcResponseError' || /^(?:OS updater|Update download|HTTP 403|Session expired)/.test(text))) {
        finish(text)
      }
      // A transport timeout can follow a successful admission. Only read status.
    }
  }
  function dispose() {
    disposed = true
    stop()
  }
  return { message, unresolved, watching, committed, observedTransaction, resume, recheck, dispose, submit }
}
