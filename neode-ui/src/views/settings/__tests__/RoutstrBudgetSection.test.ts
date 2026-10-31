import { mount, flushPromises } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import RoutstrBudgetSection from '../RoutstrBudgetSection.vue'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
const budget = (allowance = 100) => ({ allowance_sats: allowance, spent_sats: 10, remaining_sats: allowance - 10 })
function deferred<T>() { let resolve!: (v: T) => void; const promise = new Promise<T>(r => { resolve = r }); return { promise, resolve } }
const wrappers: ReturnType<typeof mount>[] = []
async function panel() { const w = mount(RoutstrBudgetSection); wrappers.push(w); await flushPromises(); return w }
const writes = () => vi.mocked(rpcClient.call).mock.calls.map(([r]) => r).filter(r => r.method === 'assistant.budget-set')
beforeEach(() => { vi.clearAllMocks(); vi.mocked(rpcClient.call).mockResolvedValue(budget()) })
afterEach(() => { wrappers.splice(0).forEach(w => w.unmount()) })
describe('Routstr allowance draft ownership', () => {
  it('preserves the allowance draft after a save outage without retrying', async () => {
    const w = await panel()
    vi.mocked(rpcClient.call).mockRejectedValueOnce(new Error('synthetic outage'))
    await w.get('input').setValue('250'); await w.get('input').trigger('keydown.enter'); await flushPromises()
    expect((w.get('input').element as HTMLInputElement).value).toBe('250')
    expect(writes()).toHaveLength(1)
    expect(w.text()).toContain('synthetic outage')
  })
  it('allows an explicit zero to disable Routstr without changing spend history', async () => {
    const w = await panel()
    expect(writes()).toHaveLength(0)
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'assistant.budget-set' ? {} : { allowance_sats: 0, spent_sats: 10, remaining_sats: 0 })
    await w.get('input').setValue('0'); await w.get('input').trigger('keydown.enter'); await flushPromises()
    expect(writes().map(r => r.params)).toEqual([{ allowance_sats: 0 }])
    expect((w.get('input').element as HTMLInputElement).value).toBe('0')
    expect(w.text()).toContain('Saved')
    expect(w.text()).toContain('10')
  })
  it('does not repeat a pending save when Enter is pressed again', async () => {
    const w = await panel(); const pending = deferred<object>()
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'assistant.budget-set' ? pending.promise : budget(200))
    await w.get('input').setValue('200')
    await w.get('input').trigger('keydown.enter'); await w.get('input').trigger('keydown.enter')
    const count = writes().length
    pending.resolve({}); await flushPromises()
    expect(count).toBe(1)
  })
  it.each(['', '-1', '1.5', '9007199254740992'])('does not submit invalid or inexact allowance %j', async value => {
    const w = await panel(); await w.get('input').setValue(value); await w.get('input').trigger('keydown.enter'); await flushPromises()
    expect(writes()).toHaveLength(0)
    expect(w.text()).toContain('Enter a whole number')
  })
  it('keeps a newer unsent allowance draft when a previous save refresh settles', async () => {
    const w = await panel(); const readback = deferred<ReturnType<typeof budget>>()
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'assistant.budget-set' ? {} : readback.promise)
    const input = w.get('input'); await input.setValue('200'); await input.trigger('keydown.enter'); await flushPromises()
    await input.setValue('300'); readback.resolve(budget(200)); await flushPromises()
    expect((input.element as HTMLInputElement).value).toBe('300')
    expect(writes()).toHaveLength(1)
    expect(writes()[0]!.params).toEqual({ allowance_sats: 200 })
  })
})
