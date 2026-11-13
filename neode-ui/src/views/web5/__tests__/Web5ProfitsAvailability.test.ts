import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import Web5 from '../Web5.vue'
import Earnings from '../Web5NetworkingProfitsSettings.vue'
vi.mock('vue-router', async (original) => ({ ...await original<typeof import('vue-router')>(), useRouter: () => ({ push: vi.fn() }) }))
const result = vi.hoisted(() => ({ data: null as unknown, error: null as unknown }))
vi.mock('@/composables/useCachedResource', async () => {
  const { ref } = await import('vue')
  return { useCachedResource: () => ({ data: ref(result.data), error: ref(result.error) }) }
})
vi.mock('@/api/rpc-client', () => ({ rpcClient: { detectUsbDevices: vi.fn().mockResolvedValue({ devices: [] }), call: vi.fn(async ({ method }: { method: string }) => { if (method === 'wallet.networking-profits') { if (result.error) throw result.error; return result.data } return { services: [], total_active: 0, total_revenue_sats: 0, revenue_by_service: {} } }) } }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
const child = { template: '<section>Web5 connections and identities</section>', methods: {
  loadPeers() {}, loadReceivedMessages() {}, loadConnectionRequests() {}, loadIdentities() {}, loadVisibility() {}, loadNostrRelays() {},
} }
const wrappers: ReturnType<typeof mount>[] = []
function render() {
  const wrapper = mount(Web5, { global: { stubs: {
    Web5ConnectedNodes: child, Web5NodeVisibility: child, Web5Identities: child, Web5NostrRelays: child,
    Web5Monitoring: child, Web5Federation: child, Web5CardIcon: true,
    RouterLink: { template: '<a><slot /></a>' },
  } } })
  wrappers.push(wrapper); return wrapper
}
afterEach(() => { wrappers.splice(0).forEach(w => w.unmount()); result.data = null; result.error = null })
describe('Web5 earnings availability', () => {
  it.each([68, 1])('shows original schema2 migration history of %s sats separately without an error', async (amount) => {
    result.data = { schema_version: 2, availability: 'migration_required', total_sats: null, content_file_sale_sats: null, fixed_film_sale_sats: null, metered_film_stream_sats: null, content_sales_sats: null, routing_fees_sats: null, history_complete: false, recent: [], legacy_reported: { total_sats: amount } }
    const summary = render()
    await flushPromises()
    const summaryText = summary.text()
    summary.unmount(); wrappers.splice(wrappers.indexOf(summary), 1)
    const detail = mount(Earnings, { global: { stubs: { DetailNavigation: true, Web5CardIcon: true, LineChart: true, ToggleSwitch: true } } })
    wrappers.push(detail); await flushPromises()
    for (const text of [summaryText, detail.text()]) {
      expect(text).toContain('Previously recorded earnings')
      expect(text).toContain(`${amount} sats`)
      expect(text).toContain('Unverified · separate from verified earnings.')
      expect(text).not.toContain('unavailable')
      expect(text).not.toContain('0 sats')
      expect(text).not.toContain('all time')
      expect(text).not.toContain('Total earned')
    }
    expect(summaryText).toContain('Web5 connections and identities')
  })
  it('shows neutral empty history without inventing a total', () => {
    result.data = { schema_version: 2, availability: 'migration_required', total_sats: null, history_complete: false, legacy_reported: null }
    const wrapper = render()
    expect(wrapper.text()).toContain('No recorded earnings yet.')
    expect(wrapper.text()).not.toContain('0 sats')
    expect(wrapper.text()).not.toContain('unavailable')
  })
  it('preserves confirmed zero as zero', () => {
    result.data = { availability: 'available', total_sats: 0, content_sales_sats: 0, routing_fees_sats: 0 }
    expect(render().text()).toContain('0 sats')
  })
  it('renders a partially unavailable breakdown safely', () => {
    result.data = { total_sats: 42, content_sales_sats: null, routing_fees_sats: 42 }
    const wrapper = render(); expect(wrapper.text()).toContain('42 sats'); expect(wrapper.text()).toContain('—')
  })
  it('keeps other Web5 cards visible after an earnings RPC failure', () => {
    result.error = new Error('unavailable')
    const wrapper = render(); expect(wrapper.text()).toContain('Web5 connections and identities'); expect(wrapper.text()).toContain('Earnings are temporarily unavailable.')
  })
})

it('labels verified forward receipts without promoting earlier reported totals', () => {
  result.data = { schema_version: 2, availability: 'forward_verified', history_complete: false,
    total_sats: 7, content_file_sale_sats: 5, fixed_film_sale_sats: 2, routing_fees_sats: null,
    legacy_reported: { total_sats: 5000 } }
  const wrapper = render()
  expect(wrapper.text()).toContain('Verified earnings since tracking began.')
  expect(wrapper.text()).toContain('7 sats')
  expect(wrapper.text()).not.toContain('5,000')
  expect(wrapper.text()).not.toContain('Earnings are temporarily unavailable.')
})


it('keeps confirmed earnings separate from original payments awaiting header verification', () => {
  result.data = { schema_version: 2, availability: 'forward_verified', history_complete: false,
    total_sats: 7, content_file_sale_sats: 7, fixed_film_sale_sats: 0, routing_fees_sats: null, unknown_sats: 546 }
  const wrapper = render()
  expect(wrapper.text()).toContain('Verified earnings')
  expect(wrapper.text()).toContain('7 sats')
  expect(wrapper.text()).toContain('546 sats awaiting verification.')
  expect(wrapper.text()).not.toContain('553 sats')
})
