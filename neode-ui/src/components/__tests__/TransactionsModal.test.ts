import { mount } from '@vue/test-utils'
import { describe, expect, it, vi } from 'vitest'
import i18n from '@/i18n'
import TransactionsModal from '../TransactionsModal.vue'
vi.mock('@/composables/useTxExplorer', () => ({ useTxExplorer: () => ({ openTx: vi.fn() }) }))
vi.mock('@/composables/useStickyAppsHeader', () => ({ useStickyAppsHeader: () => ({ contentUnderHeader: false }) }))
vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} })
const base = { tx_hash: 'a'.repeat(64), amount_sats: 12500, direction: 'outgoing' as const, num_confirmations: 1, time_stamp: 1700000000, total_fees: 8, dest_addresses: [], label: 'A payment', block_height: 0 }
const mountModal = (kind: 'lightning' | 'cashu' | 'fedimint' | 'ark') => mount(TransactionsModal, { props: { show: true, transactions: [{ ...base, kind, mint_url: 'https://mint.example.com', peer: 'Cinema' }] }, global: { plugins: [i18n], stubs: { BaseModal: { template: '<div><slot name="title-leading" /><slot /></div>' }, BumpFeeModal: true } } })
describe('Transaction details', () => {
 it('swipes filters while preserving vertical scrolling, filter rail gestures and end boundaries', async () => {
  const w = mountModal('lightning')
  const panel = w.get('.transaction-list-panel')
  const swipe = async (dx: number, dy = 0) => {
   await panel.trigger('touchstart', { touches: [{ clientX: 200, clientY: 200 }] })
   await panel.trigger('touchend', { touches: [], changedTouches: [{ clientX: 200 + dx, clientY: 200 + dy }] })
  }
  const active = () => w.get('button[aria-pressed="true"]').text()
  expect(active()).toContain('All')
  await swipe(100)
  expect(active()).toContain('All')
  await swipe(-100, 150)
  expect(active()).toContain('All')
  await swipe(-100)
  expect(active()).toContain('On-chain')
  await swipe(-100)
  expect(active()).toContain('Lightning')
  const rail = w.get('.transaction-filter-pills')
  await rail.trigger('touchstart', { touches: [{ clientX: 200, clientY: 200 }] })
  await rail.trigger('touchend', { touches: [], changedTouches: [{ clientX: 80, clientY: 200 }] })
  expect(active()).toContain('Lightning')
  await swipe(100)
  expect(active()).toContain('On-chain')
  w.unmount()
 })
 it.each(['lightning', 'cashu', 'fedimint', 'ark'] as const)('opens %s details and returns to the list', async kind => {
  const w = mountModal(kind)
  await w.get('button[aria-label^="View "]').trigger('click')
  expect(w.get('[aria-label="Transaction details"]').text()).toContain(base.tx_hash)
  expect(w.text()).toContain('12,500 sats')
  expect(w.text()).toContain(kind === 'lightning' ? 'Payment hash' : kind === 'ark' ? 'Ark operation ID' : 'Transaction reference')
  expect(w.text()).toContain('https://mint.example.com')
  await w.get('button[aria-label="Back to transactions"]').trigger('click')
  expect(w.find('[aria-label="Transaction details"]').exists()).toBe(false)
 })
})
