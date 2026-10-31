// Focused regression for the 2026-10-10 disk display change: Monitoring's
// disk card must show FREE capacity (live, post-cleanup accurate) rather than
// the used/total pair, with TB-scale formatting.

import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('vue-router', () => ({
  useRoute: () => ({ query: {} }),
  useRouter: () => ({ push: vi.fn() }),
}))

vi.mock('vue-i18n', () => ({
  useI18n: () => ({ t: (key: string) => key }),
}))

vi.mock('@/api/rpc-client', () => ({
  rpcClient: { call: vi.fn() },
}))

import Monitoring from '@/views/Monitoring.vue'
import { rpcClient } from '@/api/rpc-client'

const mockedRpc = vi.mocked(rpcClient)
const TB = 1024 ** 4
const GB = 1024 ** 3

beforeEach(() => {
  vi.clearAllMocks()
  mockedRpc.call.mockImplementation(async ({ method }: { method: string }) => {
    switch (method) {
      case 'system.stats':
        return {
          cpu_usage_percent: 5,
          mem_used_bytes: 1,
          mem_total_bytes: 2,
          disk_used_bytes: 512 * GB,
          disk_total_bytes: 2 * TB,
          uptime_secs: 60,
          load_avg_1: 0.1,
          load_avg_5: 0.1,
          load_avg_15: 0.1,
        }
      case 'monitoring.current':
        return {
          timestamp: 0,
          rpc_latency_ms: 1,
          ws_connections: 0,
          system: {
            cpu_percent: 5,
            mem_used_bytes: 1,
            mem_total_bytes: 2,
            disk_used_bytes: 512 * GB,
            disk_total_bytes: 2 * TB,
            net_rx_bytes: 0,
            net_tx_bytes: 0,
            load_avg_1: 0.1,
            load_avg_5: 0.1,
            load_avg_15: 0.1,
          },
          containers: [],
        }
      case 'monitoring.history':
        return { resolution: 'minute', count: 0, data: [] }
      case 'monitoring.alerts':
        return { alerts: [] }
      case 'monitoring.alert-rules':
        return { rules: [] }
      default:
        return {}
    }
  })
})

describe('Monitoring disk display', () => {
  it.each([
    ['null used', null, 2 * TB, '-- free / 2.0 TB'],
    ['missing used', undefined, 2 * TB, '-- free / 2.0 TB'],
    ['non-finite used', NaN, 2 * TB, '-- free / 2.0 TB'],
    ['negative used', -1, 2 * TB, '-- free / 2.0 TB'],
    ['used exceeds total', 3 * TB, 2 * TB, '-- free / 2.0 TB'],
    ['null total', 0, null, '-- free / --'],
    ['zero total', 0, 0, '-- free / --'],
    ['non-finite total', 0, Infinity, '-- free / --'],
  ])('does not invent free capacity for %s', async (_, used, total, expected) => {
    const original = mockedRpc.call.getMockImplementation()!
    mockedRpc.call.mockImplementation(async (request) => {
      const result = await original(request)
      return request.method === 'system.stats'
        ? { ...result as object, disk_used_bytes: used, disk_total_bytes: total }
        : result
    })
    const wrapper = mount(Monitoring, {
      global: {
        plugins: [createPinia()],
        stubs: { LineChart: true, ToggleSwitch: true, BackButton: true },
      },
    })
    try {
      await flushPromises()
      const card = wrapper.findAll('.monitoring-stat-card')[2]!
      expect(card.text()).toContain(expected)
      expect(card.text()).toContain('--%')
    } finally {
      wrapper.unmount()
    }
  })

  it.each([
    ['empty', 0, '0.0%', '2.0 TB free / 2.0 TB'],
    ['full', 2 * TB, '100.0%', '0 B free / 2.0 TB'],
  ])('preserves real zero values for a %s disk', async (_, used, percent, expected) => {
    const original = mockedRpc.call.getMockImplementation()!
    mockedRpc.call.mockImplementation(async (request) => {
      const result = await original(request)
      return request.method === 'system.stats'
        ? { ...result as object, disk_used_bytes: used }
        : result
    })
    const wrapper = mount(Monitoring, {
      global: {
        plugins: [createPinia()],
        stubs: { LineChart: true, ToggleSwitch: true, BackButton: true },
      },
    })
    try {
      await flushPromises()
      const card = wrapper.findAll('.monitoring-stat-card')[2]!
      expect(card.text()).toContain(expected)
      expect(card.text()).toContain(percent)
    } finally {
      wrapper.unmount()
    }
  })

  it('shows free capacity with TB units instead of used/total', async () => {
    const wrapper = mount(Monitoring, {
      global: {
        plugins: [createPinia()],
        stubs: { LineChart: true, ToggleSwitch: true, BackButton: true },
      },
    })
    await flushPromises()
    expect(wrapper.text()).toContain('1.5 TB free / 2.0 TB')
    expect(wrapper.text()).not.toContain('512 GB / 2.0 TB')
    wrapper.unmount()
  })
})
