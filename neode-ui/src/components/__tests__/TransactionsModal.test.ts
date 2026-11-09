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
