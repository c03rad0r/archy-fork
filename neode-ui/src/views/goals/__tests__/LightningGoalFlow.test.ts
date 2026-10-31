import { mount, flushPromises } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { createRouter, createMemoryHistory } from 'vue-router'
import { beforeEach, describe, it, expect, vi } from 'vitest'
import GoalDetail from '../../GoalDetail.vue'
import { useGoalStore } from '@/stores/goals'
import { rpcClient } from '@/api/rpc-client'
vi.mock('@/stores/app', () => ({ useAppStore: () => ({ packages: { 'bitcoin-knots': { state: 'running' }, lnd: { state: 'running' } } }) }))
vi.mock('@/stores/appLauncher', () => ({ useAppLauncherStore: () => ({ openSession: vi.fn() }) }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
vi.mock('@/components/ReceiveBitcoinModal.vue', () => ({ default: { template: '<div />' } }))
vi.mock('../JustworksSetup.vue', () => ({ default: { template: '<div />' } }))
vi.mock('../JustworksPayments.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@/composables/useBitcoinSync', async () => {
  const { ref } = await import('vue')
  return { acquireBitcoinSync: () => () => {}, bitcoinSynced: ref(true), bitcoinSyncLoaded: ref(true), bitcoinSyncPercent: ref(100), bitcoinBlockHeight: ref(100), bitcoinSyncEtaText: ref('') }
})
beforeEach(() => { localStorage.clear(); vi.clearAllMocks(); vi.mocked(rpcClient.call).mockResolvedValue({ balance_sats: 0 }) })
describe('Lightning goal choice and return', () => {
  it.each([
    ['accept-payments', 'open-channel'],
    ['open-a-shop', 'open-zeus-channel'],
    ['run-lightning-node', 'open-channels'],
  ])('%s bypasses the deposit and only completes channels after verification', async (goal, channelStep) => {
    const pinia = createPinia(); setActivePinia(pinia)
    const router = createRouter({ history: createMemoryHistory(), routes: [
      { path: '/dashboard/goals/:goalId', component: GoalDetail },
      { path: '/dashboard/apps/lnd/channels', component: { template: '<div />' } },
    ] })
    const path = `/dashboard/goals/${goal}`
    await router.push(path); await router.isReady()
    const wrapper = mount(GoalDetail, { global: { plugins: [pinia, router], stubs: { BalanceAmount: true, BackButton: true } } })
    await flushPromises()
    const store = useGoalStore()
    await wrapper.findAll('button').find(b => b.text() === 'Choose inbound channel')!.trigger('click')
    await flushPromises()
    expect(router.currentRoute.value.query).toEqual({ from: 'goal', goal })
    expect(store.progress[goal]!.completedSteps).toContain('fund-wallet')
    expect(store.progress[goal]!.completedSteps).not.toContain(channelStep)
    await router.push(path); await flushPromises()
    await wrapper.findAll('button').find(b => b.text() === 'Manage channels')!.trigger('click')
    await flushPromises()
    expect(store.progress[goal]!.completedSteps).not.toContain(channelStep)
    await router.push(path); await flushPromises()
    const check = () => wrapper.findAll('button').find(b => b.text() === 'Check channels and continue')!
    vi.mocked(rpcClient.call).mockResolvedValue({ channels: [{ active: false, status: 'pending_open', remote_balance: 6000000, local_balance: 0 }] })
    await check().trigger('click'); await flushPromises()
    expect(store.progress[goal]!.completedSteps).not.toContain(channelStep)
    expect(wrapper.text()).toContain('No active channel yet')
    vi.mocked(rpcClient.call).mockResolvedValue({ channels: [
      { active: true, status: 'active', remote_balance: 6000000, local_balance: 0, remote_pubkey: 'peer-a' },
      { active: true, status: 'active', remote_balance: 0, local_balance: 100000, remote_pubkey: 'peer-b' },
    ] })
    await check().trigger('click'); await flushPromises()
    expect(store.progress[goal]!.completedSteps).toContain(channelStep)
    if (goal === 'accept-payments') expect(store.getGoalStatus(goal)).toBe('completed')
    expect(vi.mocked(rpcClient.call).mock.calls.every(([r]) => ['lnd.getinfo', 'lnd.listchannels'].includes(r.method))).toBe(true)
    wrapper.unmount()
  })
})
