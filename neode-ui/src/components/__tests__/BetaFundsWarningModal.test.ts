import { useAppStore } from '@/stores/app'
import type { DataModel } from '@/types/api'
import { bitcoinSyncAvailable, bitcoinSyncLoaded, bitcoinSyncPercent } from '@/composables/useBitcoinSync'
import { createPinia, setActivePinia } from 'pinia'
import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import ReceiveBitcoinModal from '../ReceiveBitcoinModal.vue'
import SendBitcoinModal from '../SendBitcoinModal.vue'
import BetaFundsWarningModal from '../BetaFundsWarningModal.vue'
import { BETA_FUNDS_NOTICE_KEY } from '@/composables/useBetaFundsNotice'
import { rpcClient } from '@/api/rpc-client'

vi.mock('vue-router', () => ({ useRoute: () => ({ fullPath: '/dashboard' }) }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
vi.mock('qrcode', () => ({ toCanvas: vi.fn().mockResolvedValue(undefined) }))
vi.mock('@/composables/useLightningRequired', () => ({ useLightningRequired: () => ({ requireLightningReady: vi.fn().mockResolvedValue(true) }) }))

function button(label: string): HTMLButtonElement {
  const found = [...document.body.querySelectorAll('button')].find(value => value.textContent?.trim() === label)
  expect(found, `button ${label}`).toBeTruthy()
  return found as HTMLButtonElement
}

beforeEach(() => {
  setActivePinia(createPinia())
  // The funds-notice gate is exercised with a genuinely ready wallet node.
  useAppStore().data = { 'package-data': {
    'bitcoin-core': { state: 'running' }, lnd: { state: 'running' },
  } } as unknown as DataModel
  bitcoinSyncAvailable.value = true
  bitcoinSyncLoaded.value = true
  bitcoinSyncPercent.value = 100
  localStorage.removeItem(BETA_FUNDS_NOTICE_KEY)
  vi.clearAllMocks()
  document.body.innerHTML = ''
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
    if (method === 'lnd.newaddress') return { address: 'bc1qfixture' } as never
    if (method === 'lnd.getinfo') return { balance_sats: 100 } as never
    return {} as never
  })
})

describe('beta funds warning', () => {
  it('blocks receive side effects until acknowledgement, honors Leave, and remembers the decision for Send', async () => {
    const receive = mount(ReceiveBitcoinModal, { props: { show: false, autoGenerate: true }, attachTo: document.body })
    await receive.setProps({ show: true }); await flushPromises()
    expect(document.body.textContent).toContain('Funds you receive, deposit, or send now are at your own risk')
    expect(rpcClient.call).not.toHaveBeenCalled()

    button('Leave for now').click(); await flushPromises()
    expect(receive.emitted('close')).toHaveLength(1)
    expect(localStorage.getItem(BETA_FUNDS_NOTICE_KEY)).toBeNull()
    expect(rpcClient.call).not.toHaveBeenCalled()

    await receive.setProps({ show: false }); await receive.setProps({ show: true }); await flushPromises()
    button('I understand, continue').click(); await flushPromises()
    expect(localStorage.getItem(BETA_FUNDS_NOTICE_KEY)).toBe('acknowledged')
    expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({ method: 'lnd.newaddress' }))
    receive.unmount()

    vi.clearAllMocks()
    const send = mount(SendBitcoinModal, { props: { show: false }, attachTo: document.body })
    await send.setProps({ show: true }); await flushPromises()
    expect(document.body.textContent).not.toContain('Before using funds in this beta')
    expect(document.body.textContent).toContain('web5.sendBitcoinTitle')
    // After acknowledgement the ready Lightning form may inspect channels,
    // but opening it must not initiate a payment or another wallet operation.
    expect(vi.mocked(rpcClient.call).mock.calls.map(([request]) => request.method)).toEqual(['lnd.listchannels'])
    send.unmount()
  })

  it('offers the full notice again from Settings without changing acknowledgement', async () => {
    const notice = mount(BetaFundsWarningModal, { props: { show: true, revisit: true }, attachTo: document.body })
    expect(document.body.textContent).toContain('Offline signing is planned for launch')
    button('Done').click(); await flushPromises()
    expect(notice.emitted('continue')).toHaveLength(1)
    notice.unmount()
  })
})
