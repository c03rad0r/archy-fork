import { mount, flushPromises } from '@vue/test-utils'
import { reactive } from 'vue'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import WalletNodeSetup from '../WalletNodeSetup.vue'
import { walletNodeRequests, useOnchainSetup } from '@/composables/useOnchainSetup'
import { bitcoinSyncAvailable, bitcoinSynced } from '@/composables/useBitcoinSync'
const mocks = vi.hoisted(() => ({ install: vi.fn(), start: vi.fn(), packages: {} as Record<string, any> }))
vi.mock('@/stores/app', () => ({ useAppStore: () => ({ get packages() { return mocks.packages }, installPackage: mocks.install, startPackage: mocks.start }) }))
vi.mock('@/composables/useBitcoinSync', async () => { const { ref } = await import('vue'); return { bitcoinSyncAvailable: ref(false), bitcoinSynced: ref(false), bitcoinSyncPercent: ref(50), bitcoinBlockHeight: ref(450000), bitcoinSyncEtaText: ref(''), acquireBitcoinSync: () => () => {} } })
beforeEach(() => {
 mocks.packages = reactive({}); mocks.install.mockReset(); mocks.start.mockReset()
 for (const id of Object.keys(walletNodeRequests)) delete walletNodeRequests[id]
 bitcoinSyncAvailable.value = false
})
describe('inline wallet node setup', () => {
 it('offers either Bitcoin implementation, then keeps an accepted installation pending until a package update', async () => {
  const wrapper = mount(WalletNodeSetup)
  expect(wrapper.find('[data-node="lnd"] button').attributes('disabled')).toBeDefined()
  await wrapper.find('[data-node="bitcoin-core"] button').trigger('click'); await flushPromises()
  expect(mocks.install).toHaveBeenCalledExactlyOnceWith('bitcoin-core', '', 'latest')
  expect(wrapper.text()).toContain('Installing…')
  expect(wrapper.find('[data-node="bitcoin-knots"]').exists()).toBe(false)
  expect(wrapper.find('[data-node="lnd"] button').attributes('disabled')).toBeUndefined()
  wrapper.unmount()
 })
 it('makes a rejected install retryable', async () => {
  mocks.install.mockRejectedValue(new Error('Download unavailable'))
  const wrapper = mount(WalletNodeSetup)
  await wrapper.find('[data-node="bitcoin-knots"] button').trigger('click'); await flushPromises()
  expect(wrapper.text()).toContain('Download unavailable')
  expect(wrapper.find('[data-node="bitcoin-core"]').exists()).toBe(true)
  expect(wrapper.find('[data-node="bitcoin-knots"] button').attributes('disabled')).toBeUndefined()
  wrapper.unmount()
 })
 it('requires both nodes and current sync data, and shows the real block height', async () => {
  mocks.packages['bitcoin-knots'] = { state: 'running' }; mocks.packages.lnd = { state: 'running' }
  const { ready } = useOnchainSetup()
  const wrapper = mount(WalletNodeSetup)
  expect(ready.value).toBe(false)
  bitcoinSyncAvailable.value = true; await flushPromises()
  expect(wrapper.text()).toContain('450,000')
  expect(ready.value).toBe(false)
  ;(bitcoinSynced as { value: boolean }).value = true
  expect(ready.value).toBe(true)
  mocks.packages.lnd.state = 'stopped'
  expect(ready.value).toBe(false)
  wrapper.unmount()
 })
})
