import { mount, flushPromises } from '@vue/test-utils'
import { reactive } from 'vue'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import InstallVersionModal from '../InstallVersionModal.vue'
import WalletNodeSetup from '../WalletNodeSetup.vue'
import { walletNodeRequests, walletNodeErrors, walletNodeAttempts, useOnchainSetup } from '@/composables/useOnchainSetup'
import { bitcoinSyncAvailable, bitcoinSynced } from '@/composables/useBitcoinSync'
const mocks = vi.hoisted(() => ({ call: vi.fn(), install: vi.fn(), start: vi.fn(), packages: {} as Record<string, any>, data: { notifications: [] as any[] }, catalog: vi.fn() }))
vi.mock('@/views/discover/curatedApps', () => ({ fetchAppCatalog: mocks.catalog }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: mocks.call } }))
vi.mock('@/stores/app', () => ({ useAppStore: () => ({ get packages() { return mocks.packages }, get data() { return mocks.data }, installPackage: mocks.install, startPackage: mocks.start }) }))
vi.mock('@/composables/useBitcoinSync', async () => { const { ref } = await import('vue'); return { bitcoinSyncAvailable: ref(false), bitcoinSynced: ref(false), bitcoinSyncPercent: ref(50), bitcoinBlockHeight: ref(450000), bitcoinSyncEtaText: ref(''), acquireBitcoinSync: () => () => {} } })
beforeEach(() => {
 mocks.packages = reactive({}); mocks.data = reactive({ notifications: [] }); mocks.catalog.mockReset(); mocks.catalog.mockResolvedValue({ apps: ['bitcoin-core','bitcoin-knots','lnd'].map(id => ({ id, dockerImage: `registry.example/${id}:1`, version: '1' })) }); mocks.call.mockReset(); mocks.install.mockReset(); mocks.start.mockReset()
 for (const id of Object.keys(walletNodeRequests)) delete walletNodeRequests[id]
 for (const id of Object.keys(walletNodeErrors)) delete walletNodeErrors[id]
 walletNodeAttempts.clear()
 bitcoinSyncAvailable.value = false
})
describe('inline wallet node setup', () => {
 it('sends catalog metadata for LND and shows pending state while its RPC runs', async () => {
  mocks.packages['bitcoin-core'] = { state: 'installing' }
  mocks.call.mockImplementation(() => new Promise(() => {}))
  const wrapper = mount(WalletNodeSetup, { global: { stubs: { InstallVersionModal: true } } })
  await wrapper.find('[data-node="lnd"] button').trigger('click'); await flushPromises()
  expect(mocks.call).toHaveBeenCalledWith({ method: 'package.install', params: { id: 'lnd', dockerImage: 'registry.example/lnd:1', version: '1' }, timeout: 600000 })
  expect(wrapper.find('[data-node="lnd"]').text()).toContain('Installing…')
  wrapper.unmount()
 })
 it('shows an asynchronous install failure even when the transient package entry was missed', async () => {
  const wrapper = mount(WalletNodeSetup, { global: { stubs: { InstallVersionModal: true } } })
  await wrapper.find('[data-node="bitcoin-core"] button').trigger('click')
  wrapper.findComponent(InstallVersionModal).vm.$emit('confirm', '29.0', true); await flushPromises()
  mocks.data.notifications.push({ id: 'install-failed-bitcoin-core', app_id: 'bitcoin-core', level: 'error', timestamp: 'new', message: 'Install failed: image verification rejected' })
  await flushPromises()
  expect(wrapper.text()).toContain('Install failed: image verification rejected')
  expect(wrapper.find('[data-node="bitcoin-core"] button').attributes('disabled')).toBeUndefined()
  expect(wrapper.find('[data-node="lnd"] button').attributes('disabled')).toBeDefined()
  wrapper.unmount()
 })

 it('offers either Bitcoin implementation, then keeps an accepted installation pending until a package update', async () => {
  const wrapper = mount(WalletNodeSetup, { global: { stubs: { InstallVersionModal: true } } })
  expect(wrapper.find('[data-node="lnd"] button').attributes('disabled')).toBeDefined()
  await wrapper.find('[data-node="bitcoin-core"] button').trigger('click'); await flushPromises()
  expect(mocks.call).not.toHaveBeenCalled()
  wrapper.findComponent(InstallVersionModal).vm.$emit('confirm', '29.0', true); await flushPromises()
  expect(mocks.call).toHaveBeenCalledExactlyOnceWith({ method: 'package.install', params: { id: 'bitcoin-core', dockerImage: 'registry.example/bitcoin-core:1', version: '29.0', prune: true }, timeout: 600000 })
  expect(wrapper.text()).toContain('Installing…')
  expect(wrapper.find('[data-node="bitcoin-knots"]').exists()).toBe(false)
  expect(wrapper.find('[data-node="lnd"] button').attributes('disabled')).toBeUndefined()
  wrapper.unmount()
 })
 it('makes a rejected install retryable', async () => {
  mocks.call.mockRejectedValue(new Error('Download unavailable'))
  const wrapper = mount(WalletNodeSetup, { global: { stubs: { InstallVersionModal: true } } })
  await wrapper.find('[data-node="bitcoin-knots"] button').trigger('click'); await flushPromises()
  wrapper.findComponent(InstallVersionModal).vm.$emit('confirm', 'latest', false); await flushPromises()
  expect(wrapper.text()).toContain('Download unavailable')
  expect(wrapper.find('[data-node="bitcoin-core"]').exists()).toBe(true)
  expect(wrapper.find('[data-node="bitcoin-knots"] button').attributes('disabled')).toBeUndefined()
  wrapper.unmount()
 })
 it('retains LND progress after reopening and shows a later failure without losing Bitcoin', async () => {
  mocks.packages['bitcoin-core'] = { state: 'running' }
  mocks.data.notifications.push({ id: 'install-failed-lnd', app_id: 'lnd', level: 'error', timestamp: 'old', message: 'Previous failure' })
  let wrapper = mount(WalletNodeSetup, { global: { stubs: { InstallVersionModal: true } } })
  await wrapper.find('[data-node="lnd"] button').trigger('click'); await flushPromises()
  expect(wrapper.text()).not.toContain('Previous failure')
  mocks.packages.lnd = { state: 'installing', 'install-progress': { message: 'Downloading LND image…' } }
  await flushPromises()
  expect(wrapper.text()).toContain('Downloading LND image…')
  wrapper.unmount()
  delete mocks.packages.lnd
  mocks.data.notifications.push({ id: 'install-failed-lnd', app_id: 'lnd', level: 'error', timestamp: 'new', message: 'Install failed: download unavailable' })
  wrapper = mount(WalletNodeSetup, { global: { stubs: { InstallVersionModal: true } } })
  await flushPromises()
  expect(wrapper.text()).toContain('Install failed: download unavailable')
  expect(wrapper.find('[data-node="bitcoin-core"]').exists()).toBe(true)
  expect(wrapper.find('[data-node="lnd"] button').attributes('disabled')).toBeUndefined()
  wrapper.unmount()
 })
 it('refuses missing verified catalog data and remains retryable', async () => {
  mocks.packages['bitcoin-core'] = { state: 'running' }
  mocks.catalog.mockResolvedValue(null)
  const wrapper = mount(WalletNodeSetup, { global: { stubs: { InstallVersionModal: true } } })
  await wrapper.find('[data-node="lnd"] button').trigger('click'); await flushPromises()
  expect(mocks.call).not.toHaveBeenCalled()
  expect(wrapper.text()).toContain('LND installation details are unavailable')
  expect(wrapper.find('[data-node="lnd"] button').attributes('disabled')).toBeUndefined()
  wrapper.unmount()
 })
 it('does not let stale download progress hide a stopped node', () => {
  mocks.packages['bitcoin-core'] = { state: 'stopped', 'install-progress': { message: 'Downloading old image…' } }
  const wrapper = mount(WalletNodeSetup, { global: { stubs: { InstallVersionModal: true } } })
  expect(wrapper.find('[data-node="bitcoin-core"]').text()).toContain('Stopped')
  expect(wrapper.text()).not.toContain('Downloading old image')
  wrapper.unmount()
 })
 it('requires both nodes and current sync data, and shows the real block height', async () => {
  mocks.packages['bitcoin-knots'] = { state: 'running' }; mocks.packages.lnd = { state: 'running' }
  const { ready } = useOnchainSetup()
  const wrapper = mount(WalletNodeSetup, { global: { stubs: { InstallVersionModal: true } } })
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
