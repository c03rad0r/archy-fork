import { mount, flushPromises } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { afterEach, expect, it, vi } from 'vitest'
vi.mock('vue-router', () => ({ useRoute: () => ({ query: {} }), useRouter: () => ({ push: vi.fn() }) }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('@/components/BackButton.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@/components/LineChart.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@/components/ToggleSwitch.vue', () => ({ default: { template: '<div />' } }))
import Monitoring from '@/views/Monitoring.vue'
import { useHomeStatusStore } from '@/stores/homeStatus'
import { useResourcesStore } from '@/stores/resources'
import { rpcClient } from '@/api/rpc-client'

const sample = (used: number) => ({ cpu_usage_percent: used / 100, mem_used_bytes: used,
  mem_total_bytes: 2048, disk_used_bytes: used, disk_total_bytes: 2048, uptime_secs: 60,
  load_avg_1: used / 1000, load_avg_5: 0.5, load_avg_15: 0.25 })
function deferred() {
  let resolve!: (value: ReturnType<typeof sample>) => void
  let reject!: (error: Error) => void
  const promise = new Promise<ReturnType<typeof sample>>((yes, no) => { resolve = yes; reject = no })
  return { promise, resolve, reject }
}
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); sessionStorage.clear(); vi.clearAllMocks() })

it.each(['resolve', 'reject'] as const)('keeps the newest mounted poll values when an earlier poll settles late: %s', async (outcome) => {
  sessionStorage.clear()
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] })
  vi.setSystemTime(new Date('2026-01-01T00:00:00Z'))
  const network = vi.fn(() => { throw new Error('Unexpected network') })
  vi.stubGlobal('fetch', network); vi.stubGlobal('WebSocket', network)
  const old = deferred()
  const latest = deferred()
  let calls = 0
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
    if (method === 'system.stats') {
      calls++
      if (calls === 1) return sample(512)
      if (calls === 2) return old.promise
      if (calls === 3) return latest.promise
      throw new Error('Unexpected system poll')
    }
    if (method === 'monitoring.current') return { timestamp: 1767225600, system: { net_rx_bytes: 0, net_tx_bytes: 0 }, containers: [], ws_connections: 0, rpc_latency_ms: 1 }
    if (method === 'monitoring.history') return { data: [] }
    if (method === 'monitoring.alerts') return { alerts: [] }
    if (method === 'monitoring.alert-rules') return { rules: [] }
    throw new Error(`Unexpected RPC: ${method}`)
  })
  const pinia = createPinia()
  const wrapper = mount(Monitoring, { global: { plugins: [pinia] } })
  try {
    await flushPromises()
    const store = useHomeStatusStore(pinia)
    expect(store.stats.diskUsed).toBe(512)
    // Real mounted timer starts overlapping RPC calls, no direct prop/flag changes.
    await vi.advanceTimersByTimeAsync(10000)
    expect(calls).toBe(3)
    latest.resolve(sample(1024)); await flushPromises()
    const accepted = { ...store.stats }
    const acceptedAt = store.lastSystemRefreshAt
    expect(wrapper.text()).toContain('1 KB free / 2 KB')
    vi.setSystemTime(new Date('2026-01-01T00:00:12Z'))
    if (outcome === 'resolve') old.resolve(sample(0))
    else old.reject(new Error('superseded poll failed'))
    await flushPromises()
    expect(wrapper.find('[role="status"]').exists()).toBe(false)
    expect(wrapper.text()).toContain('1 KB free / 2 KB')
    expect(store.stats).toEqual(accepted)
    expect(store.lastSystemRefreshAt).toBe(acceptedAt)
    expect(store.systemLoadState).toBe('ready')
    expect(store.systemRefreshFailed).toBe(false)
    expect(network).not.toHaveBeenCalled()
  } finally { wrapper.unmount(); useResourcesStore(pinia).clearAll() }
})
