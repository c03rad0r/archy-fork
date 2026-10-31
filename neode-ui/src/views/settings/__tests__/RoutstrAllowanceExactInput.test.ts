import { mount, flushPromises } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import Panel from '../RoutstrBudgetSection.vue'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
const wrappers: ReturnType<typeof mount>[] = []
const writes = () => vi.mocked(rpcClient.call).mock.calls.map(([r]) => r).filter(r => r.method === 'assistant.budget-set')
async function panel() { const w = mount(Panel); wrappers.push(w); await flushPromises(); return w }
beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(rpcClient.call).mockResolvedValue({ allowance_sats: 100, spent_sats: 10, remaining_sats: 90 })
})
afterEach(() => wrappers.splice(0).forEach(w => w.unmount()))
describe('exact allowance text transport', () => {
  it.each(['1.0000000000000001', '9007199254740990.5', '1e-400'])('retains and rejects raw inexact text %s', async value => {
    const w = await panel()
    await w.get('input').setValue(value)
    await w.get('input').trigger('keydown.enter'); await flushPromises()
    expect(writes()).toEqual([])
    expect((w.get('input').element as HTMLInputElement).value).toBe(value)
    expect(w.text()).toContain('Enter a whole number')
    expect(w.text()).not.toContain('Saved')
    await w.get('button').trigger('click'); await flushPromises()
    expect(writes()).toEqual([])
    await w.get('input').setValue('2')
    await w.get('button').trigger('click'); await flushPromises()
    expect(writes().map(r => r.params)).toEqual([{ allowance_sats: 2 }])
  })
  it.each([
    ['0', 0], ['1', 1], ['00042', 42], [' 42 ', 42],
    ['9007199254740990', 9007199254740990], ['9007199254740991', Number.MAX_SAFE_INTEGER],
  ])('sends exact decimal integer %s without an economic cap', async (text, expected) => {
    const w = await panel(); await w.get('input').setValue(text)
    await w.get('button').trigger('click'); await flushPromises()
    expect(writes().map(r => r.params)).toEqual([{ allowance_sats: expected }])
  })
  it.each(['9007199254740992', '9007199254740993', '999999999999999999999999999999999999', '-1', '', ' ', '1.5', 'Infinity', 'NaN', '0x10'])('rejects unsupported or unsafe raw text %s', async value => {
    const w = await panel(); await w.get('input').setValue(value)
    await w.get('button').trigger('click'); await flushPromises()
    expect(writes()).toEqual([])
    expect(w.text()).toContain('Enter a whole number')
  })
})
