import { afterEach, expect, it, vi } from 'vitest'
import { defineComponent } from 'vue'
import { flushPromises, mount } from '@vue/test-utils'
import { useFleetData } from '../useFleetData'
import Fleet from '../../Fleet.vue'
import LineChart from '@/components/LineChart.vue'
import { rpcClient } from '@/api/rpc-client'

vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('vue-router', () => ({ RouterLink: { template: '<a><slot /></a>' }, useRouter: () => ({ push: vi.fn() }) }))

const sample = { timestamp: '2026-10-25T12:00:00Z', cpu_pct: 12, mem_pct: 23, disk_pct: 34 }
const mounted: ReturnType<typeof mount>[] = []
afterEach(() => {
  mounted.splice(0).forEach(w => w.unmount())
  sessionStorage.clear()
  vi.restoreAllMocks()
  vi.resetAllMocks()
})
function transport(history: (id: string) => unknown) {
  vi.mocked(rpcClient.call).mockImplementation(({ method, params }: any) => (
    method === 'telemetry.fleet-node-history'
      ? history(params.node_id)
      : Promise.resolve({ nodes: [{ node_id: 'A' }, { node_id: 'B' }], alerts: [] })
  ) as never)
}
async function harness() {
  let state!: ReturnType<typeof useFleetData>
  mounted.push(mount(defineComponent({ setup() { state = useFleetData(); return () => null } })))
  await flushPromises()
  state.selectNode('A')
  await flushPromises()
  return state
}
function chartData(s: ReturnType<typeof useFleetData>) {
  return [s.nodeHistoryCpuDatasets, s.nodeHistoryMemDatasets, s.nodeHistoryDiskDatasets]
    .map(ds => ds.value[0]!.data)
}
const invalidMetrics = [undefined, null, '', '12', 'not-a-number', false, {}, NaN, Infinity, -Infinity, -0.01, 100.01]
for (const field of ['cpu_pct', 'mem_pct', 'disk_pct'] as const) {
  it.each(invalidMetrics)(`rejects ${field}=%j atomically before chart data changes`, async value => {
    let response: unknown = { entries: [sample] }
    transport(() => Promise.resolve(response))
    const s = await harness()
    // A valid leading row cannot make a partially invalid response successful.
    response = { entries: [{ ...sample, cpu_pct: 50 }, { ...sample, [field]: value }] }
    await s.refreshAll()
    expect(s.nodeHistory.value).toEqual([sample])
    expect(chartData(s)).toEqual([[12], [23], [34]])
    expect(s.nodeHistoryLabels.value).not.toContain('NaN:NaN')
    expect(s.nodeHistoryMessage.value).toBe('History refresh failed. Showing the last received history.')
    expect(s.nodeHistoryLoading.value).toBe(false)
  })
}
it.each(['entries', 'history'])('accepts genuine zero, 100 and fractions in %s and clears prior failure', async key => {
  let response: unknown = { [key]: [sample] }
  transport(() => Promise.resolve(response))
  const s = await harness()
  response = { [key]: [{ ...sample, mem_pct: null }] }
  await s.refreshAll()
  expect(s.nodeHistoryMessage.value).toContain('last received history')
  const valid = { ...sample, cpu_pct: 0, mem_pct: 100, disk_pct: 0.25 }
  response = { [key]: [valid] }
  await s.refreshAll()
  expect(s.nodeHistory.value).toEqual([valid])
  expect(chartData(s)).toEqual([[0], [100], [0.25]])
  expect(s.nodeHistoryMessage.value).toBe('')
})
it('first invalid response is unavailable, not fabricated zero data', async () => {
  transport(() => Promise.resolve({ entries: [{ timestamp: sample.timestamp }] }))
  const s = await harness()
  expect(s.nodeHistory.value).toEqual([])
  expect(chartData(s)).toEqual([[], [], []])
  expect(s.nodeHistoryLabels.value).toEqual([])
  expect(s.nodeHistoryMessage.value).toBe('History is unavailable for this node.')
})
it('late malformed A response cannot change B history or warning', async () => {
  let resolveA!: (value: unknown) => void
  let calls = 0
  const pendingA = new Promise(resolve => { resolveA = resolve })
  const b = { ...sample, cpu_pct: 78 }
  transport(id => id === 'B' ? Promise.resolve({ entries: [b] })
    : ++calls === 1 ? Promise.resolve({ entries: [sample] }) : pendingA)
  const s = await harness()
  const refresh = s.refreshAll()
  await flushPromises()
  s.selectNode('B')
  await flushPromises()
  resolveA({ entries: [{ ...sample, timestamp: 'invalid-date', cpu_pct: null }] })
  await refresh
  expect(s.selectedNodeId.value).toBe('B')
  expect(s.nodeHistory.value).toEqual([b])
  expect(s.nodeHistoryMessage.value).toBe('')
  expect(s.nodeHistoryLoading.value).toBe(false)
})
it.each([
  { ...sample, timestamp: '' },
  { ...sample, timestamp: 'invalid-date' },
  { timestamp: sample.timestamp },
  { ...sample, cpu_pct: null },
  { ...sample, cpu_pct: 'not-a-number' },
  { ...sample, cpu_pct: 101 },
])('real mounted charts keep good data and visible failure after %j', async bad => {
  const ctx = {
    scale: vi.fn(), clearRect: vi.fn(), fillText: vi.fn(), beginPath: vi.fn(),
    moveTo: vi.fn(), lineTo: vi.fn(), stroke: vi.fn(), closePath: vi.fn(), fill: vi.fn(),
  }
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(ctx as unknown as CanvasRenderingContext2D)
  let response: unknown = { entries: [sample] }
  transport(() => Promise.resolve(response))
  const w = mount(Fleet, { global: { stubs: { BackButton: true } } })
  mounted.push(w)
  await flushPromises()
  await w.findAll('.fleet-node-card')[0]!.trigger('click')
  await flushPromises()
  response = { entries: [bad] }
  await w.findAll('button').find(b => b.text() === 'Refresh')!.trigger('click')
  await flushPromises()
  expect(w.text()).toContain('History refresh failed. Showing the last received history.')
  const charts = w.findAllComponents(LineChart)
  expect(charts).toHaveLength(3)
  expect(charts.map(c => c.props('datasets')[0]!.data)).toEqual([[12], [23], [34]])
  expect(charts.every(c => c.props('labels')!.every(label => !label.includes('NaN')))).toBe(true)
  expect(ctx.moveTo).toHaveBeenCalled()
  expect([...ctx.moveTo.mock.calls, ...ctx.lineTo.mock.calls].flat().every(Number.isFinite)).toBe(true)
  expect(ctx.fillText.mock.calls.every(call => !String(call[0]).includes('NaN'))).toBe(true)
})
