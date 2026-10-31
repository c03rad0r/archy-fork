import { mount, flushPromises } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { it, expect, vi } from 'vitest'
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

// One bounded source reproducer, not installed/runtime acceptance.
it('distinguishes retained system values after polling failure from fresh zero', async () => {
  sessionStorage.clear()
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] })
  vi.setSystemTime(new Date('2026-01-01T00:00:00Z'))
  const network = vi.fn(() => { throw new Error('Unexpected network') })
  vi.stubGlobal('fetch', network)
  vi.stubGlobal('WebSocket', network)
  let failed = false
  let failedMethod = ''
  let used = 0
  const alert = { id: 'disk-1767225500', kind: 'disk_usage', message: 'Historical threshold exceeded', value: 90, threshold: 80, timestamp: 1767225500, acknowledged: false }
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
    if (failed || method === failedMethod) throw new Error('fixture polling failure')
    if (method === 'system.stats') return { cpu_usage_percent: 5, mem_used_bytes: 1, mem_total_bytes: 2, disk_used_bytes: used, disk_total_bytes: 2048, uptime_secs: 60, load_avg_1: 0.1 }
    if (method === 'monitoring.current') return { timestamp: 1767225000, system: { net_rx_bytes: 0, net_tx_bytes: 0 }, containers: [], ws_connections: 0, rpc_latency_ms: 1 }
    if (method === 'monitoring.history') return { data: [] }
    if (method === 'monitoring.alerts') return { alerts: [alert] }
    if (method === 'monitoring.alert-rules') return { rules: [] }
    throw new Error(`Unexpected RPC: ${method}`)
  })
  const pinia = createPinia()
  const wrapper = mount(Monitoring, { global: { plugins: [pinia] } })
  try {
    await flushPromises()
    const store = useHomeStatusStore(pinia)
    const resources = useResourcesStore(pinia)
    const firstText = wrapper.text()
    const firstTime = store.lastSystemRefreshAt
    expect(firstText).toContain('0.0%')
    expect(firstText).toContain('2 KB free / 2 KB')
    expect(firstText).toContain(alert.message)
    expect(firstText).toContain('common.dismiss')
    expect(store.systemLoadState).toBe('ready')
    const fetchedAt = resources.entry('monitoring.current', true).fetchedAt
    expect(fetchedAt).toBe(firstTime)
    expect(resources.entry<any>('monitoring.current', true).data.timestamp * 1000).toBeLessThan(fetchedAt!)
    failed = true
    await vi.advanceTimersByTimeAsync(5000)
    await flushPromises()
    expect(store.lastSystemRefreshAt).toBe(firstTime)
    expect(store.systemLoadState).toBe('ready')
    expect(resources.entry('monitoring.current', true).error).toBe('fixture polling failure')
    expect(resources.entry('monitoring.current', true).fetchedAt).toBe(fetchedAt)
    const failedText = wrapper.text()
    console.log('OBSERVED', JSON.stringify({ lastSuccessUnchanged: store.lastSystemRefreshAt === firstTime, loadState: store.systemLoadState, resourceError: resources.entry('monitoring.current', true).error, failedDomIdentical: failedText === firstText, historyStillPresent: failedText.includes(alert.message) }))
    failed = false
    used = 1024
    await vi.advanceTimersByTimeAsync(5000)
    await flushPromises()
    expect(store.lastSystemRefreshAt).toBeGreaterThan(firstTime!)
    expect(wrapper.text()).toContain('1 KB free / 2 KB')
    expect(wrapper.text()).toContain(alert.message)
    expect(resources.entry('monitoring.current', true).error).toBeNull()
    expect(network).not.toHaveBeenCalled()
    expect(failedText, 'Polling failure retains the exact fresh DOM with no stale/error annotation').not.toBe(firstText)
    expect(failedText).toContain('Showing last known values.')
    expect(wrapper.find('[role="status"]').exists()).toBe(false)
    // The producer signal belongs to system.stats, not monitoring.current.
    failedMethod = 'system.stats'
    await vi.advanceTimersByTimeAsync(5000)
    await flushPromises()
    expect(resources.entry('monitoring.current', true).error).toBeNull()
    expect(wrapper.find('[role="status"]').text()).toContain('Showing last known values.')
    failedMethod = 'monitoring.current'
    await vi.advanceTimersByTimeAsync(5000)
    await flushPromises()
    expect(wrapper.find('[role="status"]').exists()).toBe(false)
    expect(resources.entry('monitoring.current', true).error).toBe('fixture polling failure')
    expect(wrapper.text()).toContain(alert.message)
    expect(network).not.toHaveBeenCalled()
  } finally {
    wrapper.unmount()
    useResourcesStore(pinia).clearAll()
    sessionStorage.clear()
    vi.useRealTimers()
    vi.unstubAllGlobals()
  }
})
