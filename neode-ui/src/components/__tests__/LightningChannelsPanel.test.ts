import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import LightningChannelsPanel from '../LightningChannelsPanel.vue'
import { rpcClient } from '@/api/rpc-client'
import { BETA_FUNDS_NOTICE_KEY } from '@/composables/useBetaFundsNotice'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('@/composables/useTxExplorer', () => ({ useTxExplorer: () => ({ openTx: vi.fn() }) }))
vi.mock('@/composables/useCachedResource', async () => {
  const { ref } = await import('vue')
  return { useCachedResource: () => ({ data: ref(null), loadState: ref('ready'), error: ref(null), refresh: vi.fn().mockResolvedValue(undefined) }) }
})
const channel = { chan_id: 'test', remote_pubkey: '02' + 'a'.repeat(64), channel_point: 'b'.repeat(64) + ':0', capacity: 100000, local_balance: 50000, remote_balance: 50000, active: true }
function open() {
  const wrapper = mount(LightningChannelsPanel, { global: { stubs: { Teleport: true } } })
  const vm = (wrapper.vm as any).$.setupState
  vm.confirmClose(channel)
  return { wrapper, vm }
}
beforeEach(() => { localStorage.setItem(BETA_FUNDS_NOTICE_KEY, 'acknowledged'); vi.clearAllMocks(); vi.mocked(rpcClient.call).mockResolvedValue({ success: true } as never) })
describe('first channel funding action', () => {
  it('keeps a valid open-channel request local until the beta notice is acknowledged', async () => {
    localStorage.removeItem(BETA_FUNDS_NOTICE_KEY)
    const wrapper = mount(LightningChannelsPanel, { global: { stubs: { Teleport: true } } })
    const vm = (wrapper.vm as any).$.setupState
    vm.openForm.peerUri = `02${'a'.repeat(64)}@peer.example`
    vm.openForm.amount = 20000
    await vm.openChannel(); await flushPromises()
    expect(vm.showFundsNotice).toBe(true)
    expect(rpcClient.call).not.toHaveBeenCalled()
    vm.continueFundsNotice(); await flushPromises()
    expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({ method: 'lnd.openchannel' }))
    expect(localStorage.getItem(BETA_FUNDS_NOTICE_KEY)).toBe('acknowledged')
    wrapper.unmount()
  })
})
describe('channel balance presentation', () => {
  it('distinguishes unavailable, verified zero, and stale amounts without sending mutations', async () => {
    const wrapper = mount(LightningChannelsPanel, { global: { stubs: { Teleport: true } } })
    const vm = (wrapper.vm as any).$.setupState
    expect(wrapper.text().match(/Unavailable/g)).toHaveLength(2)
    vm.channelsRes.data.value = { channels: [], total_inbound: 0, total_outbound: 0 }
    await flushPromises()
    expect(wrapper.text()).not.toContain('Unavailable')
    vm.channelsRes.data.value = { channels: [{ ...channel, local_reserve_sats: 1000, commitment_fee_sats: 3000, initiator: true }], total_inbound: 50000, total_outbound: 50000 }
    vm.channelsRes.error.value = 'offline'
    await flushPromises()
    expect(wrapper.text()).toContain('Showing last known channel balances')
    expect(wrapper.text()).toContain('Local reserve requirement')
    expect(wrapper.text()).toContain('local payer')
    expect(wrapper.text()).not.toContain('Total Outbound')
    expect(rpcClient.call).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})
describe('channel closing fee choice', () => {
  it('defaults to next block, preserves explicit choices, and resets a new close to Fast', async () => {
    const { wrapper, vm } = open()
    expect(vm.closeForm.feePreset).toBe('fast')
    await vm.closeChannel()
    expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({ params: { channel_point: channel.channel_point, target_conf: 1 } }))
    vm.confirmClose(channel)
    vm.closeForm.feePreset = 'standard'
    await vm.closeChannel()
    expect(rpcClient.call).toHaveBeenLastCalledWith(expect.objectContaining({ params: { channel_point: channel.channel_point, target_conf: 6 } }))
    vm.confirmClose(channel)
    expect(vm.closeForm.feePreset).toBe('fast')
    expect(vm.openForm.feePreset).toBe('fast')
    wrapper.unmount()
  })
  it.each([['standard', 6], ['medium', 3], ['fast', 1]])('forwards %s target and never automatically retries the mutation', async (preset, target) => {
    const { wrapper, vm } = open(); vm.closeForm.feePreset = preset
    await vm.closeChannel()
    expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({ method: 'lnd.closechannel', params: { channel_point: channel.channel_point, target_conf: target }, maxRetries: 1 }))
    expect(vm.closeTarget).toBeNull(); wrapper.unmount()
  })
  it('sends the custom rate instead of a confirmation target', async () => {
    const { wrapper, vm } = open(); vm.closeForm.feePreset = 'custom'; vm.closeForm.customSatPerVbyte = 25; vm.closeForm.customConfTarget = 3
    await vm.closeChannel()
    expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({ params: { channel_point: channel.channel_point, sat_per_vbyte: 25 } }))
    wrapper.unmount()
  })
  it.each([0.5, -1, 5001, NaN, Infinity])('rejects invalid custom rate %s before RPC', async rate => {
    const { wrapper, vm } = open(); vm.closeForm.feePreset = 'custom'; vm.closeForm.customSatPerVbyte = rate
    await vm.closeChannel(); expect(rpcClient.call).not.toHaveBeenCalled(); expect(vm.closeError).toBeTruthy(); wrapper.unmount()
  })
  it('requires a custom value and accepts a custom confirmation target', async () => {
    const { wrapper, vm } = open(); vm.closeForm.feePreset = 'custom'
    await vm.closeChannel(); expect(rpcClient.call).not.toHaveBeenCalled()
    vm.closeForm.customConfTarget = 2; await vm.closeChannel()
    expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({ params: { channel_point: channel.channel_point, target_conf: 2 } })); wrapper.unmount()
  })
  it('keeps the chosen fee and error visible when LND rejects a close', async () => {
    vi.mocked(rpcClient.call).mockRejectedValue(new Error('Peer is offline'))
    const { wrapper, vm } = open(); vm.closeForm.feePreset = 'fast'
    await vm.closeChannel(); expect(vm.closeTarget).not.toBeNull(); expect(vm.closeError).toBe('Peer is offline'); expect(vm.closeForm.feePreset).toBe('fast'); wrapper.unmount()
  })
  it('prevents duplicate submits while a close is pending', async () => {
    let finish!: (value: unknown) => void
    vi.mocked(rpcClient.call).mockImplementation(() => new Promise(resolve => { finish = resolve }) as never)
    const { wrapper, vm } = open(); const pending = vm.closeChannel(); await vm.closeChannel()
    expect(rpcClient.call).toHaveBeenCalledTimes(1); finish({ success: true }); await pending; await flushPromises(); wrapper.unmount()
  })
})

it('shows only the two setup cards and opens the funding form without spending', async () => {
  const wrapper = mount(LightningChannelsPanel, { props: { setupOnly: true }, global: { stubs: { Teleport: true } } })
  expect(wrapper.text()).toContain('Open incoming channel')
  expect(wrapper.text()).toContain('Fund a channel')
  expect(wrapper.text()).not.toContain('Local channel balance')
  expect(wrapper.text()).not.toContain('No channels yet')
  await wrapper.findAll('button').find(b => b.text() === 'Fund a channel')!.trigger('click')
  await flushPromises()
  expect(wrapper.text()).toContain('Open Channel')
  expect(rpcClient.call).not.toHaveBeenCalled()
  wrapper.unmount()
})
