import { afterEach, describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import Web5 from '../Web5.vue'
const result = vi.hoisted(() => ({ data: null as unknown, error: null as unknown }))
vi.mock('@/composables/useCachedResource', async () => {
  const { ref } = await import('vue')
  return { useCachedResource: () => ({ data: ref(result.data), error: ref(result.error) }) }
})
vi.mock('@/api/rpc-client', () => ({ rpcClient: { detectUsbDevices: vi.fn().mockResolvedValue({ devices: [] }) } }))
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
  it('keeps Web5 visible for schema2 migration-required null amounts without inventing zero or using legacy totals', () => {
    result.data = { schema_version: 2, availability: 'migration_required', total_sats: null, content_sales_sats: null, routing_fees_sats: null, legacy_reported: { total_sats: 12345 } }
    const wrapper = render()
    expect(wrapper.text()).toContain('Web5 connections and identities')
    expect(wrapper.text()).toContain('Earnings are temporarily unavailable.')
    expect(wrapper.text()).not.toContain('0 sats'); expect(wrapper.text()).not.toContain('12,345')
  })
  it('preserves confirmed zero as zero', () => {
    result.data = { availability: 'available', total_sats: 0, content_sales_sats: 0, routing_fees_sats: 0 }
    expect(render().text()).toContain('0 sats')
  })
  it('renders a partially unavailable breakdown safely', () => {
    result.data = { total_sats: 42, content_sales_sats: null, routing_fees_sats: 42 }
    const wrapper = render(); expect(wrapper.text()).toContain('42 sats'); expect(wrapper.text()).toContain('Unavailable')
  })
  it('keeps other Web5 cards visible after an earnings RPC failure', () => {
    result.error = new Error('unavailable')
    const wrapper = render(); expect(wrapper.text()).toContain('Web5 connections and identities'); expect(wrapper.text()).toContain('Earnings are temporarily unavailable.')
  })
})
