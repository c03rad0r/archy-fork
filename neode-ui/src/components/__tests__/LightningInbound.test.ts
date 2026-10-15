import { mount } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import LightningChannelsPanel from '../LightningChannelsPanel.vue'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('@/composables/useTxExplorer', () => ({ useTxExplorer: () => ({ openTx: vi.fn() }) }))
vi.mock('@/composables/useCachedResource', async () => {
  const { ref } = await import('vue')
  return { useCachedResource: () => ({ data: ref(null), loadState: ref('ready'), error: ref(null), refresh: vi.fn() }) }
})
beforeEach(() => vi.clearAllMocks())
describe('inbound purchase handoff', () => {
  it('offers inbound before self funding and never pays or opens a channel', async () => {
    vi.mocked(rpcClient.call).mockResolvedValueOnce({ identity_pubkey: '03' + 'a'.repeat(64), synced_to_chain: true }).mockResolvedValueOnce({ connected: true })
    const w = mount(LightningChannelsPanel, { global: { stubs: { Teleport: true } } })
    expect(w.text().indexOf('Buy inbound')).toBeLessThan(w.text().indexOf('Fund your own'))
    const vm = (w.vm as any).$.setupState
    await vm.startInboundPurchase()
    expect(vm.inboundReady).toBe(true)
    expect(vi.mocked(rpcClient.call).mock.calls.map(([r]) => r.method)).toEqual(['lnd.getinfo', 'lnd.connectpeer'])
    expect(w.find('a[href="https://channels.zeuslsp.com/"]').exists()).toBe(true)
    w.unmount()
  })
  it.each([false, undefined])('blocks unsynced or unknown sync state (%s)', async synced => {
    vi.mocked(rpcClient.call).mockResolvedValueOnce({ identity_pubkey: '03' + 'a'.repeat(64), synced_to_chain: synced })
    const w = mount(LightningChannelsPanel, { global: { stubs: { Teleport: true } } })
    const vm = (w.vm as any).$.setupState
    await vm.startInboundPurchase()
    expect(vm.inboundReady).toBe(false)
    expect(rpcClient.call).toHaveBeenCalledTimes(1)
    expect(w.find('a[href="https://channels.zeuslsp.com/"]').exists()).toBe(false)
    w.unmount()
  })
  it('blocks malformed node identities before connecting', async () => {
    vi.mocked(rpcClient.call).mockResolvedValueOnce({ identity_pubkey: 'not-a-key', synced_to_chain: true })
    const w = mount(LightningChannelsPanel, { global: { stubs: { Teleport: true } } })
    const vm = (w.vm as any).$.setupState
    await vm.startInboundPurchase()
    expect(vm.inboundReady).toBe(false)
    expect(rpcClient.call).toHaveBeenCalledTimes(1)
    w.unmount()
  })
  it('allows retry after a peer failure and refreshes readiness when reopened', async () => {
    const info = { identity_pubkey: '03' + 'a'.repeat(64), synced_to_chain: true }
    vi.mocked(rpcClient.call).mockResolvedValueOnce(info).mockRejectedValueOnce(new Error('Peer offline'))
    const w = mount(LightningChannelsPanel, { global: { stubs: { Teleport: true } } })
    const vm = (w.vm as any).$.setupState
    await vm.startInboundPurchase()
    expect(vm.inboundError).toBe('Peer offline')
    vi.mocked(rpcClient.call).mockResolvedValueOnce(info).mockResolvedValueOnce({ connected: true })
    await vm.prepareInbound()
    expect(vm.inboundReady).toBe(true)
    expect(vm.inboundError).toBeNull()
    vi.mocked(rpcClient.call).mockRejectedValueOnce(new Error('Wallet locked'))
    await vm.startInboundPurchase()
    expect(vm.inboundReady).toBe(false)
    w.unmount()
  })
  it('does not treat a queued connection as ready', async () => {
    vi.mocked(rpcClient.call).mockResolvedValueOnce({ identity_pubkey: '03' + 'a'.repeat(64), synced_to_chain: true }).mockResolvedValueOnce({ connected: false })
    const w = mount(LightningChannelsPanel, { global: { stubs: { Teleport: true } } })
    const vm = (w.vm as any).$.setupState
    await vm.startInboundPurchase()
    expect(vm.inboundReady).toBe(false)
    expect(vm.inboundError).toContain('not connected')
    w.unmount()
  })
})
