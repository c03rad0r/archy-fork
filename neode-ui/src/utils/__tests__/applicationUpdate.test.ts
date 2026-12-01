import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useApplicationUpdate } from '../applicationUpdate'

const call = vi.hoisted(() => vi.fn())
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call } }))
const release = 'a'.repeat(64)
const version = '2.1.27'
const tx = (phase: string, id = 'new', release_identity = release) => ({ phase, id, release_identity, version })
let transaction: ReturnType<typeof tx> | null
let reply: () => Promise<unknown>
const applies = () => call.mock.calls.filter(([r]) => r.method === 'update.apply')
const poll = () => vi.advanceTimersByTimeAsync(2001)

beforeEach(() => {
  vi.useFakeTimers()
  sessionStorage.clear()
  transaction = null
  reply = async () => ({ accepted: true, transaction_kind: 'public' })
  call.mockReset().mockImplementation(async ({ method }) => method === 'update.apply' ? reply() :
    { application_transaction: transaction, current_version: version, update_in_progress: false })
})
afterEach(() => { vi.useRealTimers(); sessionStorage.clear() })

describe('single-submit application update', () => {
  it('observes while the POST is pending, ignores unrelated results and binds the first exact transaction', async () => {
    let answer!: () => void
    reply = () => new Promise<void>(resolve => { answer = resolve })
    const owner = useApplicationUpdate()
    transaction = tx('aborted', 'old')
    const pending = owner.submit(version, release)
    await owner.submit(version, release)
    await poll()
    expect(applies()).toHaveLength(1)
    expect(applies()[0]![0]).toMatchObject({ params: { release_identity: release }, maxRetries: 1 })
    expect(owner.unresolved.value).toBe(true)
    transaction = tx('committed', 'unrelated', 'b'.repeat(64)); await poll()
    expect(owner.unresolved.value).toBe(true)
    transaction = tx('installing'); await poll()
    expect(owner.message.value).toContain('installing')
    transaction = tx('committed', 'replacement'); await poll()
    expect(owner.unresolved.value).toBe(true)
    transaction = tx('committed'); await poll()
    expect(owner.message.value).toContain('Application update committed')
    answer(); await pending
    expect(applies()).toHaveLength(1)
    owner.dispose()
  })

  it('resumes an ambiguous submission without replay, bounds polling, and permits a read-only recheck', async () => {
    reply = async () => { throw Error('HTTP 504: Gateway Timeout') }
    const first = useApplicationUpdate()
    await first.submit(version, release)
    transaction = tx('prepared'); await poll()
    first.dispose()
    const next = useApplicationUpdate(); next.resume()
    transaction = tx('committed', 'different'); await poll()
    await vi.advanceTimersByTimeAsync(301_000)
    expect(next.watching.value).toBe(false)
    expect(next.unresolved.value).toBe(true)
    expect(next.message.value).toContain('unconfirmed')
    const reads = call.mock.calls.length
    await poll(); expect(call).toHaveBeenCalledTimes(reads)
    transaction = tx('committed')
    next.recheck(); await poll()
    expect(next.message.value).toContain('committed')
    expect(applies()).toHaveLength(1)
    next.dispose()
  })

  it('shows a confirmed storage refusal immediately and allows a later retry', async () => {
    const message = 'Installation stopped before any changes. The OTA recovery storage limit was reached.'
    reply = async () => { throw Object.assign(new Error(message), { name: 'RpcResponseError' }) }
    const owner = useApplicationUpdate()
    await owner.submit(version, release)
    expect(owner.message.value).toBe(message)
    expect(owner.unresolved.value).toBe(false)
    expect(owner.watching.value).toBe(false)
    owner.dispose()
  })

  it.each([
    'Update submission was not acknowledged by the owner for the selected release',
    'independent public update submission refused; installed pair not acknowledged',
    'public update owner status unavailable',
  ])('follows a late durable pointer after ambiguous RPC reply: %s', async message => {
    reply = async () => { const error = new Error(message); error.name = 'RpcResponseError'; throw error }
    const owner = useApplicationUpdate()
    await owner.submit(version, release)
    expect(owner.unresolved.value).toBe(true)
    transaction = tx('installing'); await poll()
    expect(owner.message.value).toContain('installing')
    transaction = tx('committed'); await poll()
    expect(owner.message.value).toContain('Application update committed')
    expect(applies()).toHaveLength(1)
    owner.dispose()
  })

  it.each(['recovery-requested','recovering','restored-pending-start','restored','aborted'])('reports %s as recovery', async phase => {
    const owner = useApplicationUpdate()
    await owner.submit(version, release)
    transaction = tx(phase); await poll()
    expect(owner.message.value).toContain('entered recovery (' + phase + ')')
    expect(owner.unresolved.value).toBe(false)
    owner.dispose()
  })

  it('joins an existing exact active transaction without a new POST', async () => {
    transaction = tx('verifying')
    const owner = useApplicationUpdate(); await owner.submit(version, release)
    expect(applies()).toHaveLength(0)
    transaction = tx('committed'); await poll()
    expect(owner.message.value).toContain('committed'); owner.dispose()
  })

  it('directs a confirmed protected admission to the separate workspace and OS views', async () => {
    reply = async () => ({ accepted: true, transaction_kind: 'protected' })
    const owner = useApplicationUpdate(); await owner.submit(version, release)
    expect(owner.message.value).toContain('Protected update accepted')
    expect(owner.unresolved.value).toBe(false); owner.dispose()
  })
})
