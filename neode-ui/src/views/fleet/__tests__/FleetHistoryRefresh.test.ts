import { afterEach, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import Fleet from '../../Fleet.vue'
import { rpcClient } from '@/api/rpc-client'

vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('vue-router', () => ({
  RouterLink: { template: '<a><slot /></a>' },
  useRouter: () => ({ push: vi.fn() }),
}))
afterEach(() => { sessionStorage.clear(); vi.clearAllMocks() })
const sample = { timestamp: '2026-10-25T12:00:00Z', cpu_pct: 12, mem_pct: 23, disk_pct: 34 }
const options = { global: { stubs: { BackButton: true, LineChart: true } } }

it.each([{}, { entries: 'invalid' }, { entries: [null] }, { entries: [{ cpu_pct: 12 }] }])(
  'retains selected history with a visible warning for malformed response %j', async malformed => {
    let response: unknown = { history: [sample] }
    vi.mocked(rpcClient.call).mockImplementation(({ method }) => Promise.resolve(
      method === 'telemetry.fleet-node-history' ? response
        : { nodes: [{ node_id: 'fixture' }], alerts: [] },
    ) as never)
    const wrapper = mount(Fleet, options)
    try {
      await flushPromises()
      await wrapper.get('.fleet-node-card').trigger('click')
      await flushPromises()
      const chart = () => wrapper.findAll('line-chart-stub')[0]!
      expect(chart().attributes('labels')).toBeDefined()
      const retainedLabels = chart().attributes('labels')
      response = malformed
      const refresh = wrapper.findAll('button').find(button => button.text() === 'Refresh')!
      await refresh.trigger('click')
      await flushPromises()
      expect(wrapper.text()).toContain('History refresh failed. Showing the last received history.')
      expect(chart().attributes('labels')).toBe(retainedLabels)
      response = { entries: [] }
      await refresh.trigger('click')
      await flushPromises()
      expect(wrapper.text()).not.toContain('History refresh failed.')
      expect(wrapper.findAll('line-chart-stub')).toHaveLength(0)
    } finally { wrapper.unmount() }
  },
)

it('keeps Refresh pending until selected history recovers from an unsupported response', async () => {
  let historyCalls = 0
  let finish!: (value: unknown) => void
  vi.mocked(rpcClient.call).mockImplementation(({ method }) => {
    if (method === 'telemetry.fleet-node-history') {
      if (++historyCalls === 1) return Promise.reject(new Error('Method not found'))
      return new Promise(resolve => { finish = resolve }) as never
    }
    return Promise.resolve({ nodes: [{ node_id: 'fixture', node_name: 'Synthetic node' }], alerts: [] }) as never
  })
  const wrapper = mount(Fleet, options)
  try {
    await flushPromises()
    await wrapper.get('.fleet-node-card').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('History is unavailable for this node.')
    const refresh = wrapper.findAll('button').find(button => button.text() === 'Refresh')!
    await refresh.trigger('click')
    await flushPromises()
    expect(historyCalls).toBe(2)
    expect(refresh.attributes('disabled')).toBeDefined()
    expect(refresh.text()).toBe('Refreshing...')
    finish({ entries: [sample] })
    await flushPromises()
    expect(wrapper.text()).not.toContain('History is unavailable for this node.')
    expect(wrapper.text()).toContain('CPU History')
    expect(refresh.attributes('disabled')).toBeUndefined()
  } finally { wrapper.unmount() }
})
