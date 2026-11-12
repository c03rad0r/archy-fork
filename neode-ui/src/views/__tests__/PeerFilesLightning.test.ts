import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { keepCashuAttempt, readCashuAttempt, EXPIRED_CASHU_QUOTE_NATIVE, type CashuQuote } from '@/composables/peerCashuPurchase'
import { createPinia } from 'pinia'
import PeerFiles from '../PeerFiles.vue'
import { rpcClient } from '@/api/rpc-client'
import { BETA_FUNDS_NOTICE_KEY } from '@/composables/useBetaFundsNotice'
vi.mock('vue-router', () => ({
  RouterLink: { template: '<a><slot /></a>' },
  useRoute: () => ({ fullPath: '/dashboard/cloud/peers/peer.onion' }),
  useRouter: () => ({ push: vi.fn() }),
}))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn(), federationListNodes: vi.fn(), payLightningInvoice: vi.fn() } }))
vi.mock('@/composables/useAudioPlayer', () => ({ useAudioPlayer: () => ({ play: vi.fn() }) }))
const hash = 'a'.repeat(64)
const onchainFixture = { operation_id:'22222222-2222-4222-8222-222222222222',price_sats:546,phase:'quoted',network:'mainnet',external_exposure:false,address:null,fee_sats:null,max_fee_sats:null,template_sha256:null,txid:null,paid:false,change_allocation_ambiguous:false,can_switch_method:false,retired_unallocated:false }
const item = { id: 'paid-file', filename: 'bought.txt', mime_type: 'text/plain', size_bytes: 4, description: '', access: { paid: { price_sats: 5, accepted: ['lightning', 'ecash'] } } }
const receiptKey = 'peer-file-lightning:peer.onion:paid-file'
const cashuQuoteFixture: CashuQuote = { state: 'confirmation_required', network: 'mainnet', mint_url: 'https://original-mint.example.test', operation_id: '12345678-1234-4234-8234-123456789abc', envelope_sha256: 'b'.repeat(64), gross_token_sats: 6, seller_net_sats: 5, wallet_debit_sats: 7, expires_at: 2_000_000_000 }
const download = vi.fn()
// Models the node's guarded native payment RPC, not a browser-side LND call.
const nativePay = vi.fn()
async function open() {
  const wrapper = mount(PeerFiles, { props: { peerId: 'peer.onion' }, global: { plugins: [createPinia()], stubs: { Teleport: true } } })
  await flushPromises()
  // Drive the actual component payment handlers, asserting RPC effects rather
  // than a duplicate implementation of the payment state machine.
  const vm = (wrapper.vm as any).$.setupState
  vm.openPayModal(item)
  await flushPromises()
  return { wrapper, vm }
}
beforeEach(() => {
  localStorage.clear(); localStorage.setItem(BETA_FUNDS_NOTICE_KEY, 'acknowledged'); vi.clearAllMocks()
  vi.mocked(rpcClient.federationListNodes).mockResolvedValue({ nodes: [] } as never)
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
    if (method === 'content.purchase') return cashuQuoteFixture
    if (method === 'content.invoice-create') return { operation_id:'11111111-1111-4111-8111-111111111111', bolt11: 'ln-test', payment_hash: hash, price_sats: 5,external_exposure:false }
    if (method === 'content.invoice-pay') return nativePay()
    if (method === 'content.download-peer-invoice' || method === 'content.invoice-download') return download()
    return { items: [], attempts: [], attempt: null }
  })
  nativePay.mockReset().mockResolvedValue({ status: 'succeeded' } as never)
  download.mockReset().mockResolvedValue({error:'Original payment is unresolved'})
})
describe('first paid Cloud file action', () => {
  it('shows the beta notice before opening payment choices or requesting a quote', async () => {
    localStorage.removeItem(BETA_FUNDS_NOTICE_KEY)
    const wrapper = mount(PeerFiles, { props: { peerId: 'peer.onion' }, global: { plugins: [createPinia()], stubs: { Teleport: true } } })
    await flushPromises()
    const vm = (wrapper.vm as any).$.setupState
    vm.openPayModal(item)
    await flushPromises()
    expect(vm.showFundsNotice).toBe(true)
    expect(vm.payItem).toBeNull()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([request]) =>
      ['content.purchase', 'content.invoice-create', 'content.invoice-pay', 'content.onchain-expose', 'content.onchain-pay'].includes(request.method),
    )).toBe(false)
    vm.leavePaymentChoices()
    expect(localStorage.getItem(BETA_FUNDS_NOTICE_KEY)).toBeNull()
    wrapper.unmount()
  })
})
describe('Lightning file delivery recovery', () => {
  it('keeps the QR Copy and payment actions reachable in one modal scrollport', async () => {
    const { wrapper, vm } = await open()
    vm.openQrPay()
    await vi.waitFor(() => expect(wrapper.find('.payment-qr-footer').exists()).toBe(true))
    await vm.payWithInvoice()
    await vi.waitFor(() => expect(vm.invoiceData?.bolt11).toBe('ln-test'))
    const modal = wrapper.get('.payment-qr-modal')
    const footer = modal.get('.payment-qr-footer')
    const copy = modal.findAll('button').find(button => button.text() === 'Copy')!
    expect(modal.classes()).toContain('overflow-y-auto')
    expect(modal.find('.payment-qr-scroll').exists()).toBe(false)
    expect(modal.find('.payment-qr-request').exists()).toBe(false)
    expect(modal.find('.rounded-xl.border').exists()).toBe(false)
    expect(modal.text()).toContain('ln-test')
    expect(modal.find('button[aria-expanded="false"]').text()).toBe('Show full invoice')
    await modal.find('button[aria-expanded="false"]').trigger('click')
    await flushPromises()
    expect(modal.get('button[aria-expanded="true"]').text()).toBe('Hide full invoice')
    expect(copy.element.compareDocumentPosition(footer.element) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(footer.element.contains(copy.element)).toBe(false)
    expect(modal.text()).toContain('Lightning invoice')
    expect(footer.text()).toContain('Cancel')
    wrapper.unmount()
  })
  it('does not offer on-chain for a seller price below the native dust floor', async () => {
    const {wrapper,vm}=await open()
    expect(wrapper.text()).not.toContain('Pay with my node on-chain')
    vm.openQrPay()
    await flushPromises()
    expect(vm.qrTab).toBe('lightning')
    expect(wrapper.findAll('.payment-qr-tabs button').map(button=>button.text())).toEqual(['Lightning'])
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method.startsWith('content.onchain-'))).toBe(false)
    wrapper.unmount()
  })
  it('blocks an expired Cashu quote before any RPC, then explicitly cancels the unspent intent before a fresh choice', async () => {
    const { wrapper, vm } = await open()
    const expired = { ...cashuQuoteFixture, expires_at: Math.floor(Date.now() / 1000) - 1 }
    keepCashuAttempt('peer.onion', item.id, expired, false)
    vm.cashuQuote = expired
    vm.payMode = 'ecash-confirm'
    vm.ecashPlan = { cashu: 10, fedimint: 0, ark: 0, total: 10, chosen: 'cashu' }
    const before = vi.mocked(rpcClient.call).mock.calls.length
    await vm.confirmEcashPay()
    expect(vi.mocked(rpcClient.call).mock.calls).toHaveLength(before)
    expect(readCashuAttempt('peer.onion', item.id)?.dispatched).toBe(false)
    expect(vm.purchaseError).toContain('payment request has expired')
    await flushPromises()
    expect(wrapper.text()).toContain('Choose payment method')
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'content.cancel-purchase') return { state: 'cancelled_unspent', operation_id: expired.operation_id }
      return { items: [], attempts: [], attempt: null }
    })
    await vm.cancelExpiredCashuQuote()
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([c]) => c.method === 'content.cancel-purchase')).toHaveLength(1)
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c]) => c.method === 'content.payment-status')).toBe(false)
    expect(readCashuAttempt('peer.onion', item.id)).toBeNull()
    expect(vm.payMode).toBe('choose')
    wrapper.unmount()
  })
  it('treats only the native pre-accept expiry rejection as safe to clear the local dispatched marker', async () => {
    const { wrapper, vm } = await open()
    keepCashuAttempt('peer.onion', item.id, cashuQuoteFixture, false)
    vm.cashuQuote = cashuQuoteFixture
    vm.ecashPlan = { cashu: 10, fedimint: 0, ark: 0, total: 10, chosen: 'cashu' }
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'content.purchase') throw new Error(EXPIRED_CASHU_QUOTE_NATIVE)
      return { items: [], attempts: [], attempt: null }
    })
    await vm.confirmEcashPay()
    expect(readCashuAttempt('peer.onion', item.id)?.dispatched).toBe(false)
    expect(vm.cashuQuoteExpired).toBe(true)
    expect(vm.purchaseError).toContain('Choose a payment method to start again')
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([c]) => c.method === 'content.purchase')).toHaveLength(1)
    wrapper.unmount()
  })
  it('opens and cancels payment choices without payment-status or cancellation RPCs', async () => {
    const { wrapper, vm } = await open()
    expect(vm.payMode).toBe('choose')
    expect(vm.paymentLookupPending).toBe(false)
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c]) => /payment-status|invoice-status|onchain-attempt|cancel/.test(c.method))).toBe(false)
    vm.closePayModal()
    expect(vm.payItem).toBeNull()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c]) => /payment-status|invoice-status|onchain-attempt|cancel/.test(c.method))).toBe(false)
    wrapper.unmount()
  })
  it('permits an unpaid external QR rail switch without polling or a node wallet send', async () => {
    const { wrapper, vm } = await open()
    vm.onchainAttempt = { ...onchainFixture, external_exposure: true, address: 'bc1qexampleaddress' }
    vm.lnReceipt = { operation_id: '11111111-1111-4111-8111-111111111111', payment_hash: hash, price_sats: 546, external_exposure: true, origin: 'external', state: 'pending' }
    const before = vi.mocked(rpcClient.call).mock.calls.length
    expect(await vm.permitFreshOtherRail(item, 'peer.onion')).toBe(true)
    expect(vi.mocked(rpcClient.call).mock.calls).toHaveLength(before)
    expect(nativePay).not.toHaveBeenCalled()
    vm.lnReceipt = { ...vm.lnReceipt, external_exposure: false, origin: 'native' }
    expect(await vm.permitFreshOtherRail(item, 'peer.onion')).toBe(false)
    vm.lnReceipt = null
    vm.onchainAttempt = { ...onchainFixture, external_exposure: false }
    expect(await vm.permitFreshOtherRail(item, 'peer.onion')).toBe(false)
    expect(vi.mocked(rpcClient.call).mock.calls).toHaveLength(before)
    wrapper.unmount()
  })
  it('reopens a saved external Lightning invoice locally instead of checking or sending', async () => {
    localStorage.setItem(receiptKey, JSON.stringify({
      operation_id: '11111111-1111-4111-8111-111111111111', bolt11: 'ln-test',
      payment_hash: hash, price_sats: 5, external_exposure: true, origin: 'external', state: 'pending',
    }))
    const { wrapper, vm } = await open()
    expect(vm.hasReadyExternalInvoice).toBe(true)
    expect(wrapper.text()).toContain('Open saved Lightning invoice')
    expect(wrapper.text()).not.toContain('Checking payment status')
    const before = vi.mocked(rpcClient.call).mock.calls.length
    await vm.reopenExternalInvoice()
    expect(vm.payMode).toBe('qr')
    expect(vm.qrTab).toBe('lightning')
    expect(vm.invoiceData.bolt11).toBe('ln-test')
    expect(vi.mocked(rpcClient.call).mock.calls.slice(before)).toHaveLength(0)
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('opens a confirmed on-chain delivery from HTTP cache without another payment', async () => {
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'content.onchain-recover') return { ...onchainFixture, paid: true }
      if (method === 'content.onchain-download') return { owned: true, mime_type: 'video/mp4', size_bytes: 200000000 }
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    await vm.pollOnchain(onchainFixture.operation_id)
    expect(vm.viewerUrl).toBe('/api/peer-content/peer.onion/paid-file')
    expect(vm.viewerMime).toBe('video/mp4')
    const calls = vi.mocked(rpcClient.call).mock.calls.map(([call]) => call)
    expect(calls.find(call => call.method === 'content.onchain-download')?.params).toMatchObject({ operation_id: onchainFixture.operation_id, content_id: item.id })
    expect(calls.some(call => ['lnd.sendcoins', 'content.request-onchain'].includes(call.method))).toBe(false)
    wrapper.unmount()
  })
  it('opens a cached ecash purchase without transferring base64 into the UI', async () => {
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'content.purchase') return { state: 'delivered', owned: true, owned_content_id: item.id, mime_type: 'video/mp4', size_bytes: 200000000 }
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    vm.ecashPlan = { cashu: 10, fedimint: 0, ark: 0, total: 10, chosen: 'cashu' }
    await vm.confirmEcashPay()
    expect(vm.viewerUrl).toBe('/api/peer-content/peer.onion/paid-file')
    expect(vm.viewerMime).toBe('video/mp4')
    expect(vi.mocked(rpcClient.call).mock.calls.find(([v]) => v.method === 'content.purchase')![0].params).toMatchObject({ content_id: item.id, max_wallet_debit: Number.MAX_SAFE_INTEGER })
    expect(vi.mocked(rpcClient.call).mock.calls.find(([v]) => v.method === 'content.purchase')![0].maxRetries).toBe(1)
    wrapper.unmount()
  })
  it('does not issue a duplicate ecash purchase while delivery is pending', async () => {
    let finish!: (value: unknown) => void
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'content.purchase') return await new Promise(resolve => { finish = resolve })
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    vm.ecashPlan = { cashu: 10, fedimint: 0, ark: 0, total: 10, chosen: 'cashu' }
    const first = vm.confirmEcashPay()
    await vm.confirmEcashPay()
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([v]) => v.method === 'content.purchase')).toHaveLength(1)
    finish({ error: 'Delivery needs recovery; do not pay again' })
    await first
    expect(vm.purchaseError).toContain('Payment is processing')
    wrapper.unmount()
  })
  it('retries delivery after a seller rejection without paying, requesting another invoice, or showing its diagnostics', async () => {
    download.mockResolvedValue({ error: 'private seller delivery provider diagnostic' })
    const { wrapper, vm } = await open()
    await vm.payWithLightning()
    expect(vm.lnError).toContain('Downloading your file')
    expect(vm.lnError).not.toContain('private seller')
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ payment_hash: hash })
    vm.closePayModal(); vm.openPayModal(item)
    await vm.payWithLightning()
    expect(nativePay).toHaveBeenCalledTimes(1)
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([v]) => v.method === 'content.invoice-create')).toHaveLength(1)
    expect(download).toHaveBeenCalledTimes(2)
    expect(vi.mocked(rpcClient.call).mock.calls.find(([v]) => v.method === 'content.invoice-download')![0].params).toEqual({onion:'peer.onion',content_id:item.id,operation_id:'11111111-1111-4111-8111-111111111111'})
    wrapper.unmount()
  })
  it.each(['result', 'rejection'])('does not trust provider diagnostics from an invoice RPC %s', async mode => {
    vi.mocked(rpcClient.call).mockImplementation(async ({method})=>{
      if(method!=='content.invoice-create')return {items:[],attempts:[],attempt:null}
      if(mode==='rejection')throw new Error('private seller Lightning provider rejection')
      return {state:'unknown',error:'private seller Lightning provider diagnostic'}
    })
    const {wrapper,vm}=await open();await vm.payWithInvoice()
    expect(vm.invoiceError).toContain(mode==='rejection'?'Could not create a Lightning invoice':'Your saved invoice is not ready')
    expect(vm.invoiceError).not.toContain('private seller')
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('recovers the same node-owned payment operation after an ambiguous reply', async () => {
    nativePay.mockRejectedValueOnce(new Error('Connection lost')).mockResolvedValue({status:'succeeded'})
    download.mockResolvedValue({ error: 'Pending' })
    const first = await open(); await first.vm.payWithLightning(); first.wrapper.unmount()
    const second = await open(); await second.vm.payWithLightning()
    // RPC recovery may be repeated; the node dispatch-once engine owns spending.
    const requests=vi.mocked(rpcClient.call).mock.calls.filter(([v])=>v.method==='content.invoice-pay')
    expect(requests).toHaveLength(2)
    expect(requests.map(([v])=>v.params)).toEqual([requests[0]![0].params,requests[0]![0].params])
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([v])=>v.method==='content.invoice-create')).toHaveLength(1)
    expect(download).toHaveBeenCalledTimes(1)
    second.wrapper.unmount()
  })
  it('opens cached delivery through HTTP without a base64 file in the response', async () => {
    download.mockResolvedValue({ owned: true, mime_type: 'video/mp4', size_bytes: 206165161 })
    const { wrapper, vm } = await open()
    await vm.payWithLightning()
    expect(vm.viewerUrl).toBe('/api/peer-content/peer.onion/paid-file')
    expect(vm.viewerMime).toBe('video/mp4')
    expect(localStorage.getItem(receiptKey)).toBeNull()
    expect(vi.mocked(rpcClient.call).mock.calls.find(([v]) => v.method === 'content.invoice-download')![0].params).toMatchObject({operation_id:'11111111-1111-4111-8111-111111111111'})
    expect(nativePay).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })
  it('never pays again when the saved receipt is corrupt', async () => {
    localStorage.setItem(receiptKey, '{broken')
    const { wrapper, vm } = await open()
    await vm.payWithLightning()
    expect(nativePay).not.toHaveBeenCalled()
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([v]) => v.method === 'content.invoice-create')).toHaveLength(0)
    wrapper.unmount()
  })
  it('allows external wallet tab switching with an unpaid Lightning request without sending node funds', async () => {
    localStorage.setItem(receiptKey, JSON.stringify({ bolt11: 'ln-test', payment_hash: hash, price_sats: 546, state: 'pending' }))
    const { wrapper, vm } = await open()
    vm.openPayModal({ ...item, access: { paid: { price_sats: 546, accepted: ['lightning', 'onchain'] } } })
    vm.openQrPay(); await flushPromises()
    expect(vm.payMode).toBe('qr')
    expect(vm.qrTab).toBe('onchain')
    vm.selectQrTab('lightning'); await flushPromises()
    expect(vm.qrTab).toBe('lightning')
    vm.selectQrTab('onchain'); await flushPromises()
    expect(vm.qrTab).toBe('onchain')
    expect(vi.mocked(rpcClient.call).mock.calls.some(([v]) => ['content.invoice-pay', 'content.onchain-pay', 'content.purchase', 'lnd.sendcoins'].includes(v.method))).toBe(false)
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('switches to an on-chain address while an external invoice request is in flight', async () => {
    let finishInvoice!: (value: unknown) => void
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'content.invoice-create') return await new Promise(resolve => { finishInvoice = resolve })
      if (method === 'content.onchain-expose') return { ...onchainFixture, external_exposure: true, address: 'bc1qexampleaddress', phase: 'exposed' }
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    vm.openPayModal({ ...item, access: { paid: { price_sats: 546, accepted: ['lightning', 'onchain'] } } })
    vm.qrTab = 'lightning'
    const invoice = vm.payWithInvoice()
    await flushPromises()
    expect(typeof finishInvoice).toBe('function')
    vm.selectQrTab('onchain')
    await flushPromises()
    expect(vm.qrTab).toBe('onchain')
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c]) => c.method === 'content.onchain-expose')).toBe(true)
    finishInvoice({ operation_id: '11111111-1111-4111-8111-111111111111', bolt11: 'ln-test', payment_hash: hash, price_sats: 546, external_exposure: true })
    await invoice
    expect(vm.qrTab).toBe('onchain')
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ payment_hash: hash, external_exposure: true })
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c]) => ['content.invoice-pay', 'content.onchain-pay', 'content.purchase', 'lnd.sendcoins'].includes(c.method))).toBe(false)
    wrapper.unmount()
  })
  it('switches external Lightning to on-chain and back after Back without polling or cancelling either request', async () => {
    const original = vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args => {
      if (args.method === 'content.onchain-expose') return { ...onchainFixture, external_exposure: true, address: 'bc1qexampleaddress' }
      if (args.method === 'content.invoice-create') return { operation_id: '11111111-1111-4111-8111-111111111111', bolt11: 'ln-test', payment_hash: hash, price_sats: 546, external_exposure: true }
      return original(args)
    })
    const { wrapper, vm } = await open()
    vm.openPayModal({ ...item, access: { paid: { price_sats: 546, accepted: ['lightning', 'onchain'] } } })
    vm.qrTab = 'lightning'
    await vm.payWithInvoice()
    expect(vm.invoiceData?.bolt11).toBe('ln-test')
    vm.selectQrTab('onchain')
    await vi.waitFor(() => expect(vm.onchainData?.address).toBe('bc1qexampleaddress'))
    vm.backToPaymentChoices()
    expect(vm.payMode).toBe('choose')
    vm.openQrPay()
    expect(vm.payMode).toBe('qr')
    vm.selectQrTab('lightning')
    await vi.waitFor(() => expect(vm.invoiceData?.bolt11).toBe('ln-test'))
    expect(vm.onchainData?.address).toBe('bc1qexampleaddress')
    const methods = vi.mocked(rpcClient.call).mock.calls.map(([call]) => call.method)
    expect(methods.filter(method => method === 'content.invoice-create')).toHaveLength(1)
    expect(methods.filter(method => method === 'content.onchain-expose')).toHaveLength(1)
    expect(methods.some(method => ['content.payment-status', 'content.invoice-attempt', 'content.onchain-attempt', 'content.cancel-purchase', 'content.invoice-cancel', 'content.onchain-cancel', 'content.invoice-pay', 'content.onchain-pay'].includes(method))).toBe(false)
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('leaves both external QR requests idle across tab switches and Cancel until I have sent payment', async () => {
    try {
      const original=vi.mocked(rpcClient.call).getMockImplementation()!
      vi.mocked(rpcClient.call).mockImplementation(async args=>{
        if(args.method==='content.invoice-create')return {operation_id:'11111111-1111-4111-8111-111111111111',bolt11:'ln-test',payment_hash:hash,price_sats:546,external_exposure:true}
        if(args.method==='content.onchain-expose')return {...onchainFixture,external_exposure:true,address:'bc1qexampleaddress'}
        return original(args)
      })
      const {wrapper,vm}=await open()
      vm.openPayModal({...item,access:{paid:{price_sats:546,accepted:['lightning','onchain']}}})
      vm.qrTab='lightning';await vm.payWithInvoice()
      expect(vm.invoiceData?.bolt11).toBe('ln-test')
      await flushPromises()
      expect(wrapper.find('code.truncate').text()).toBe('ln-test')
      expect(wrapper.findAll('button').filter(button => button.text() === 'Show full invoice')).toHaveLength(1)
      const footer = wrapper.find('.payment-qr-footer')
      expect(footer.findAll('button').map(button => button.text())).toEqual(['Back', "I've sent payment", 'Cancel'])
      await wrapper.findAll('button').find(button => button.text() === 'Show full invoice')!.trigger('click')
      expect(wrapper.findAll('button').some(button => button.text() === 'Hide full invoice')).toBe(true)
      vm.selectQrTab('onchain')
      await vi.waitFor(()=>expect(vm.onchainData?.address).toBe('bc1qexampleaddress'))
      vi.useFakeTimers()
      await vi.advanceTimersByTimeAsync(15000)
      vm.selectQrTab('lightning');await vi.advanceTimersByTimeAsync(15000)
      vm.backToPaymentChoices();vm.closePayModal();await vi.advanceTimersByTimeAsync(15000)
      const methods=vi.mocked(rpcClient.call).mock.calls.map(([call])=>call.method)
      expect(methods.filter(method=>method==='content.invoice-create')).toHaveLength(1)
      expect(methods.filter(method=>method==='content.onchain-expose')).toHaveLength(1)
      expect(methods.some(method=>['content.invoice-recover','content.invoice-status','content.onchain-recover','content.onchain-attempt','content.invoice-cancel','content.onchain-cancel','content.invoice-pay','content.onchain-pay','content.purchase'].includes(method))).toBe(false)
      expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({external_exposure:true,state:'pending'})
      wrapper.unmount()
    }finally{vi.useRealTimers()}
  })
  it('checks an external Lightning request exactly once after I have sent payment, preserving its journal',async()=>{
    vi.useFakeTimers()
    try{
      const original=vi.mocked(rpcClient.call).getMockImplementation()!
      vi.mocked(rpcClient.call).mockImplementation(async args=>{
        if(args.method==='content.invoice-create')return {operation_id:'11111111-1111-4111-8111-111111111111',bolt11:'ln-test',payment_hash:hash,price_sats:5,external_exposure:true}
        if(args.method==='content.invoice-recover')return {operation_id:'11111111-1111-4111-8111-111111111111',paid:false}
        return original(args)
      })
      const {wrapper,vm}=await open();vm.qrTab='lightning';await vm.payWithInvoice()
      expect(vi.mocked(rpcClient.call).mock.calls.filter(([v])=>v.method==='content.invoice-recover')).toHaveLength(0)
      await vm.checkExternalPayment()
      expect(vm.invoiceError).toContain('No payment received yet')
      expect(vi.mocked(rpcClient.call).mock.calls.filter(([v])=>v.method==='content.invoice-recover')).toHaveLength(1)
      await vi.advanceTimersByTimeAsync(15000)
      vm.closePayModal();await vi.advanceTimersByTimeAsync(15000)
      expect(vi.mocked(rpcClient.call).mock.calls.filter(([v])=>v.method==='content.invoice-recover')).toHaveLength(1)
      expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({external_exposure:true,state:'pending'})
      wrapper.unmount()
    }finally{vi.useRealTimers()}
  })
  it('does not deliver a late explicit check into the chooser after Back',async()=>{
    let finish!:(value:unknown)=>void
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>{
      if(args.method==='content.invoice-create')return {operation_id:'11111111-1111-4111-8111-111111111111',bolt11:'ln-test',payment_hash:hash,price_sats:5,external_exposure:true}
      if(args.method==='content.invoice-recover')return new Promise(resolve=>{finish=resolve})
      return original(args)
    })
    const {wrapper,vm}=await open();vm.qrTab='lightning';await vm.payWithInvoice()
    const check=vm.checkExternalPayment();await flushPromises()
    vm.backToPaymentChoices()
    expect(vm.payMode).toBe('choose')
    finish({operation_id:'11111111-1111-4111-8111-111111111111',paid:true})
    await check
    expect(vm.viewerUrl).toBeNull()
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({state:'pending'})
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.invoice-download')).toBe(false)
    wrapper.unmount()
  })
  it('checks an external on-chain address exactly once after I have sent payment, without a node spend',async()=>{
    vi.useFakeTimers()
    try{
      const original=vi.mocked(rpcClient.call).getMockImplementation()!
      vi.mocked(rpcClient.call).mockImplementation(async args=>{
        if(args.method==='content.onchain-expose')return {...onchainFixture,external_exposure:true,address:'bc1qexampleaddress'}
        if(args.method==='content.onchain-recover')return {...onchainFixture,external_exposure:true,address:'bc1qexampleaddress'}
        return original(args)
      })
      const {wrapper,vm}=await open()
      vm.openPayModal({...item,access:{paid:{price_sats:546,accepted:['lightning','onchain']}}})
      vm.payMode='qr';vm.qrTab='onchain';await vm.loadOnchainQr()
      expect(vi.mocked(rpcClient.call).mock.calls.filter(([v])=>v.method==='content.onchain-recover')).toHaveLength(0)
      await vm.checkExternalPayment()
      expect(vm.onchainError).toContain('No payment received yet')
      await vi.advanceTimersByTimeAsync(15000)
      vm.closePayModal();await vi.advanceTimersByTimeAsync(15000)
      const methods=vi.mocked(rpcClient.call).mock.calls.map(([call])=>call.method)
      expect(methods.filter(method=>method==='content.onchain-recover')).toHaveLength(1)
      expect(methods.some(method=>['content.onchain-pay','content.invoice-pay','content.purchase'].includes(method))).toBe(false)
      wrapper.unmount()
    }finally{vi.useRealTimers()}
  })
  it('does not poll an external on-chain address when the node wallet payment action is selected',async()=>{
    const {wrapper,vm}=await open()
    vm.openPayModal({...item,access:{paid:{price_sats:546,accepted:['lightning','onchain']}}})
    vm.onchainAttempt={...onchainFixture,external_exposure:true,address:'bc1qexampleaddress'}
    await vm.payOnchain()
    expect(vm.lnError).toContain('external wallet request')
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>['content.onchain-recover','content.onchain-pay','content.onchain-prepare'].includes(call.method))).toBe(false)
    wrapper.unmount()
  })
  it('stops external invoice polling when returning to payment choices', async () => {
    vi.useFakeTimers()
    try {
      const { wrapper, vm } = await open()
      await vm.payWithInvoice()
      const before = vi.mocked(rpcClient.call).mock.calls.filter(([c]) => c.method === 'content.invoice-status').length
      vm.backToPaymentChoices()
      expect(vm.payMode).toBe('choose')
      await vi.advanceTimersByTimeAsync(10000)
      expect(vi.mocked(rpcClient.call).mock.calls.filter(([c]) => c.method === 'content.invoice-status')).toHaveLength(before)
      wrapper.unmount()
    } finally { vi.useRealTimers() }
  })
  it('does not send payment if the recovery record cannot be saved', async () => {
    const { wrapper, vm } = await open()
    const save = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('Storage full') })
    await vm.payWithLightning()
    expect(nativePay).not.toHaveBeenCalled()
    save.mockRestore(); wrapper.unmount()
  })
  it('reopens ecash after a returned terminal failure while retaining failed-attempt history', async () => {
    nativePay.mockResolvedValue({ status: 'failed', failure_reason: 'Insufficient channel balance' } as never)
    const original = vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args => args.method === 'wallet.ecash-balance' ? { cashu_sats: 10 } : original(args))
    const { wrapper, vm } = await open()
    vm.openPayModal({ ...item, access: { paid: { price_sats: 5, accepted: ['lightning', 'ecash'] } } })
    await vm.payWithLightning(); await flushPromises()
    expect(vm.hasBlockingLightningReceipt).toBe(false)
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ state: 'failed', payment_hash: hash })
    expect(wrapper.text()).toContain('Pay from this node’s ecash wallet')
    await vm.prepareEcashPay()
    expect(vm.ecashPlan.chosen).toBe('cashu')
    expect(nativePay).toHaveBeenCalledTimes(1)
    expect(download).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('resolves an old-backend exception using definitive LND state', async () => {
    nativePay.mockRejectedValue(new Error('Payment failed: Insufficient channel balance'))
    const original = vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args => args.method === 'lnd.paymentstatus' ? { status: 'failed', failure_reason: 'Insufficient channel balance' } : original(args))
    const { wrapper, vm } = await open(); await vm.payWithLightning()
    expect(vm.hasBlockingLightningReceipt).toBe(false)
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ state: 'failed' })
    expect(vi.mocked(rpcClient.call).mock.calls.find(([v]) => v.method === 'lnd.paymentstatus')![0].params).toEqual({ payment_hash: hash })
    expect(download).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('does not treat a legacy receipt of unknown exposure as canceled from local LND failure', async () => {
    localStorage.setItem(receiptKey, JSON.stringify({ bolt11: 'ln-test', payment_hash: hash, price_sats: 5 }))
    const original = vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args => args.method === 'lnd.paymentstatus' ? { status: 'failed', failure_reason: 'No route' } : original(args))
    const { wrapper, vm } = await open(); await vm.payWithLightning()
    expect(vm.hasBlockingLightningReceipt).toBe(true)
    expect(nativePay).not.toHaveBeenCalled()
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([v]) => ['content.invoice-create','content.invoice-pay'].includes(v.method))).toHaveLength(0)
    wrapper.unmount()
  })
  it('keeps ambiguous attempts recoverable and prevents another payment method', async () => {
    nativePay.mockRejectedValue(new Error('Connection lost'))
    const original = vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args => args.method === 'lnd.paymentstatus' ? { status: 'unknown' } : original(args))
    const { wrapper, vm } = await open(); await vm.payWithLightning()
    expect(vm.hasBlockingLightningReceipt).toBe(true)
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ state: 'pending' })
    await vm.prepareEcashPay()
    vm.ecashPlan = { cashu: 10, fedimint: 0, ark: 0, total: 10, chosen: 'cashu' }
    await vm.confirmEcashPay(); await vm.payOnchain()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([v]) => ['content.download-peer-paid', 'content.request-onchain', 'lnd.sendcoins'].includes(v.method))).toBe(false)
    expect(nativePay).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('returns known in-flight recovery promptly without a long delivery call or another payment', async () => {
    localStorage.setItem(receiptKey, JSON.stringify({ bolt11: 'saved', payment_hash: hash, price_sats: 5, state: 'pending' }))
    const original = vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args => args.method === 'lnd.paymentstatus' ? { status: 'pending' } : original(args))
    const { wrapper, vm } = await open()
    await vm.payWithLightning()
    expect(vm.lnPaying).toBe(false)
    expect(vm.lnError).toContain('saved Lightning payment may still be processing')
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c]) => ['content.invoice-create', 'content.download-peer-invoice'].includes(c.method))).toBe(false)
    expect(nativePay).not.toHaveBeenCalled()
    vm.closePayModal()
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ state: 'pending' })
    wrapper.unmount()
  })
  it('requests a fresh QR invoice after a confirmed failed local attempt', async () => {
    localStorage.setItem(receiptKey, JSON.stringify({ bolt11: 'failed-old', payment_hash: hash, price_sats: 5, state: 'failed' }))
    const { wrapper, vm } = await open()
    await vm.payWithInvoice()
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([c]) => c.method === 'content.invoice-create')).toHaveLength(1)
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ bolt11: 'ln-test', state: 'pending' })
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })

// Append inside the existing PeerFilesLightning describe; uses real mounted component.
it('does not pay when an invoice arrives after closing and reopening the same file', async () => {
  let reply!: (value: unknown) => void
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'content.invoice-create'
    ? await new Promise(resolve => { reply = resolve }) : { items: [], attempts: [], attempt: null })
  const { wrapper, vm } = await open()
  const pending = vm.payWithLightning()
  await flushPromises()
  expect(typeof reply).toBe('function')
  vm.closePayModal(); vm.openPayModal(item)
  reply({ bolt11: 'ln-test', payment_hash: hash, price_sats: 5 })
  await pending
  expect(nativePay).not.toHaveBeenCalled()
  expect(vm.payItem.id).toBe(item.id)
  expect(vm.lnPaying).toBe(false)
  expect(localStorage.getItem(receiptKey)).toBeNull()
  wrapper.unmount()
})
it('retains a late invoice for its original file without changing another file modal', async () => {
  let reply!: (value: unknown) => void
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'content.invoice-create'
    ? await new Promise(resolve => { reply = resolve }) : { items: [], attempts: [], attempt: null })
  const { wrapper, vm } = await open()
  const pending = vm.payWithInvoice()
  await flushPromises()
  expect(typeof reply).toBe('function')
  await vm.payWithInvoice()
  expect(vi.mocked(rpcClient.call).mock.calls.filter(([v]) => v.method === 'content.invoice-create')).toHaveLength(1)
  vm.closePayModal(); vm.openPayModal({ ...item, id: 'second-file' })
  reply({ bolt11: 'ln-test', payment_hash: hash, price_sats: 5 })
  await pending
  expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ payment_hash: hash })
  expect(vm.payItem.id).toBe('second-file')
  expect(vm.invoiceData).toBeNull()
  expect(vm.lnReceipt).toBeNull()
  expect(vm.invoiceWaiting).toBe(false)
  wrapper.unmount()
})
it('keeps a new file balance preparation busy when an older preparation finishes', async () => {
  const replies: ((value: unknown) => void)[] = []
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'wallet.ecash-balance'
    ? await new Promise(resolve => { replies.push(resolve) }) : { items: [], attempts: [], attempt: null })
  const { wrapper, vm } = await open()
  const first = vm.prepareEcashPay()
  await flushPromises()
  expect(replies).toHaveLength(1)
  vm.closePayModal(); vm.openPayModal({ ...item, id: 'second-file' })
  const second = vm.prepareEcashPay()
  await flushPromises()
  expect(replies).toHaveLength(2)
  replies[0]!({ cashu_sats: 100 })
  await first
  expect(vm.ecashPreparing).toBe(true)
  expect(vm.ecashPlan).toBeNull()
  replies[1]!({ cashu_sats: 20 })
  await second
  expect(vm.ecashPreparing).toBe(false)
  expect(vm.ecashPlan.cashu).toBe(20)
  wrapper.unmount()
})
it('cannot deliver a late paid invoice into another file modal', async () => {
  let reply!: (value: unknown) => void
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
    if (method === 'content.invoice-status') return { paid: true }
    if (method === 'content.download-peer-invoice') return await new Promise(resolve => { reply = resolve })
    return { items: [], attempts: [], attempt: null }
  })
  const { wrapper, vm } = await open()
  const invoice = { bolt11: 'ln-test', payment_hash: hash, price_sats: 5 }
  vm.qrTab = 'lightning'
  vm.payMode = 'qr'
  vm.invoiceData = invoice
  const pending = vm.pollInvoice({ item, onion: 'peer.onion', invoice, generation: vm.paymentGeneration })
  await flushPromises()
  vm.closePayModal(); vm.openPayModal({ ...item, id: 'second-file' })
  reply({ owned: true, mime_type: 'video/mp4' })
  await pending
  expect(vm.viewerUrl).toBeNull()
  expect(vm.payItem.id).toBe('second-file')
  expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ state: 'succeeded' })
  wrapper.unmount()
})
it('persists a dispatched Lightning result after closing without changing another file', async () => {
  let reply!: (value: unknown) => void
  nativePay.mockImplementation(async () => await new Promise<unknown>(resolve => { reply = resolve }) as never)
  download.mockResolvedValue({ error: 'Delivery remains recoverable' })
  const { wrapper, vm } = await open()
  const pending = vm.payWithLightning()
  await flushPromises()
  expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ state: 'pending' })
  vm.closePayModal(); vm.openPayModal({ ...item, id: 'second-file' })
  reply({ status: 'succeeded' })
  await pending
  expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ state: 'succeeded' })
  expect(vm.payItem.id).toBe('second-file')
  expect(vm.viewerUrl).toBeNull()
  expect(vm.lnReceipt).toBeNull()
  expect(vm.lnError).toBe('')
  expect(nativePay).toHaveBeenCalledTimes(1)
  wrapper.unmount()
})
it('does not dispatch Lightning when its invoice arrives after component unmount', async () => {
  let reply!: (value: unknown) => void
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => method === 'content.invoice-create'
    ? await new Promise(resolve => { reply = resolve }) : { items: [], attempts: [], attempt: null })
  const { wrapper, vm } = await open()
  const pending = vm.payWithLightning()
  await flushPromises()
  expect(typeof reply).toBe('function')
  wrapper.unmount()
  reply({ bolt11: 'ln-test', payment_hash: hash, price_sats: 5 })
  await pending
  expect(nativePay).not.toHaveBeenCalled()
  expect(localStorage.getItem(receiptKey)).toBeNull()
})
it('retains already dispatched Lightning evidence after unmount without opening playback', async () => {
  let reply!: (value: unknown) => void
  nativePay.mockImplementation(async () => await new Promise<unknown>(resolve => { reply = resolve }) as never)
  download.mockResolvedValue({ owned: true, mime_type: 'video/mp4' })
  const { wrapper, vm } = await open()
  const pending = vm.payWithLightning()
  await flushPromises()
  wrapper.unmount()
  reply({ status: 'succeeded' })
  await pending
  expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ state: 'succeeded' })
  expect(vm.viewerUrl).toBeNull()
})

  it('does not create an address, attempt or onchain send for a 545-sat file', async () => {
    const { wrapper, vm } = await open()
    vm.openPayModal({ ...item, access: { paid: { price_sats: 545, accepted: ['onchain', 'lightning', 'ecash'] } } })
    await vm.payOnchain()
    await vm.loadOnchainQr()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => ['content.onchain-create', 'content.onchain-expose', 'content.onchain-pay', 'lnd.sendcoins'].includes(call.method))).toBe(false)
    expect(vm.paymentActionBusy).toBe(false)
    expect(vm.hasBlockingLightningReceipt).toBe(false)
    expect(vm.lnError).toContain('546')
    wrapper.unmount()
  })
  it('allows the exact 546-sat boundary and never dispatches a changed seller amount', async () => {
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'content.onchain-create') return { ...onchainFixture, price_sats: 547 }
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    vm.openPayModal({ ...item, access: { paid: { price_sats: 546, accepted: ['onchain', 'lightning', 'ecash'] } } })
    await vm.payOnchain()
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([v]) => v.method === 'content.onchain-create')).toHaveLength(1)
    expect(vi.mocked(rpcClient.call).mock.calls.some(([v]) => v.method === 'lnd.sendcoins')).toBe(false)
    expect(vm.lnError).toContain('changed the payment amount')
    expect(vm.paymentActionBusy).toBe(false)
    wrapper.unmount()
  })

  it.each([
    ['copyInvoice', 'invoiceData', 'invoiceCopied', { bolt11: 'invoice-one', payment_hash: hash, price_sats: 5 }],
    ['copyOnchain', 'onchainData', 'onchainCopied', { address: 'address-one', amount_sats: 546 }],
  ] as const)('ignores late %s completion after reopening the same file', async (method, data, copied, value) => {
    let resolve!: () => void
    const writeText = vi.fn(() => new Promise<void>(done => { resolve = done }))
    const previous = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
    const { wrapper, vm } = await open()
    try {
      vm[data] = value
      const pending = vm[method]()
      vm.closePayModal(); vm.openPayModal(item)
      vm[data] = { ...value }
      resolve(); await pending
      expect(vm[copied]).toBe(false)
      expect(writeText).toHaveBeenCalledTimes(1)
    } finally {
      wrapper.unmount()
      if (previous) Object.defineProperty(navigator, 'clipboard', previous)
      else Reflect.deleteProperty(navigator, 'clipboard')
    }
  })
  it.each([
    ['copyInvoice', 'invoiceData', 'invoiceCopied', { bolt11: 'invoice-one', payment_hash: hash, price_sats: 5 }],
    ['copyOnchain', 'onchainData', 'onchainCopied', { address: 'address-one', amount_sats: 546 }],
  ] as const)('does not let the old %s timer reset a reopened modal', async (method, data, copied, value) => {
    const previous = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: vi.fn().mockResolvedValue(undefined) } })
    const { wrapper, vm } = await open()
    vi.useFakeTimers()
    try {
      vm[data] = value
      await vm[method]()
      expect(vm[copied]).toBe(true)
      await vi.advanceTimersByTimeAsync(1000)
      vm.closePayModal(); vm.openPayModal(item)
      vm[data] = { ...value }
      await vm[method]()
      await vi.advanceTimersByTimeAsync(1000)
      expect(vm[copied]).toBe(true)
      await vi.advanceTimersByTimeAsync(1000)
      expect(vm[copied]).toBe(false)
    } finally {
      wrapper.unmount(); vi.useRealTimers()
      if (previous) Object.defineProperty(navigator, 'clipboard', previous)
      else Reflect.deleteProperty(navigator, 'clipboard')
    }
  })

})


describe('Seller-authoritative external invoice lifecycle', () => {
  it('unlocks alternate methods only after the seller confirms the saved external invoice canceled and unpaid', async () => {
    localStorage.setItem(receiptKey, JSON.stringify({ bolt11: 'ln-test', payment_hash: hash, price_sats: 5, state: 'pending' }))
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'lnd.paymentstatus') throw new Error('Unknown external payment')
      if (method === 'content.invoice-status') return { paid: false, state: 'canceled', can_switch_method: true }
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    await vm.payWithLightning()
    expect(vm.hasBlockingLightningReceipt).toBe(false)
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ payment_hash: hash, state: 'failed' })
    expect(vm.lnError).toContain('seller confirmed')
    expect(nativePay).not.toHaveBeenCalled()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => ['content.invoice-create', 'content.download-peer-invoice'].includes(call.method))).toBe(false)
    wrapper.unmount()
  })
  it.each([
    { paid: false },
    { paid: false, state: 'open', expires_at: 1, can_switch_method: false },
    { paid: false, state: 'unknown', can_switch_method: false },
    { paid: false, state: 'canceled' },
    { paid: false, state: 'accepted', can_switch_method: true },
  ])('retains the saved attempt when seller status does not prove terminal cancellation: %j', async response => {
    localStorage.setItem(receiptKey, JSON.stringify({ bolt11: 'ln-test', payment_hash: hash, price_sats: 5, state: 'pending' }))
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'lnd.paymentstatus') throw new Error('Unknown external payment')
      if (method === 'content.invoice-status') return response
      if (method === 'content.download-peer-invoice') return { error: 'Payment is still pending' }
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    await vm.payWithLightning()
    expect(vm.hasBlockingLightningReceipt).toBe(true)
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({ payment_hash: hash, state: 'pending' })
    expect(nativePay).not.toHaveBeenCalled()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => call.method === 'content.invoice-create')).toBe(false)
    wrapper.unmount()
  })
})

describe('Durable node Cashu purchases', () => {
  it('shows the exact quoted debit and confirms its immutable terms without the legacy send RPC', async () => {
    let purchaseCalls = 0
    vi.mocked(rpcClient.call).mockImplementation(async ({method}) => {
      if (method === 'content.purchase') return ++purchaseCalls === 1 ? cashuQuoteFixture : {state:'delivered',owned:true,owned_content_id:item.id,mime_type:'text/plain'}
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open()
    await vm.prepareEcashPay()
    expect(vm.cashuQuote.wallet_debit_sats).toBe(7)
    expect(wrapper.text()).toContain('fees/rounding: 2 sats')
    expect(purchaseCalls).toBe(1)
    await vm.confirmEcashPay()
    const calls=vi.mocked(rpcClient.call).mock.calls.map(([call])=>call)
    const requests=calls.filter(call=>call.method==='content.purchase')
    expect(requests[0]?.params).not.toHaveProperty('consent')
    expect(requests[1]?.params).toMatchObject({max_wallet_debit:7,consent:{operation_id:cashuQuoteFixture.operation_id,envelope_sha256:cashuQuoteFixture.envelope_sha256,wallet_debit_sats:7}})
    expect(calls.some(call=>call.method==='content.download-peer-paid')).toBe(false)
    expect(vm.viewerUrl).toContain('/paid-file')
    wrapper.unmount()
  })
  it('recovers after a lost submit reply and remount without confirming another payment', async () => {
    let count=0
    vi.mocked(rpcClient.call).mockImplementation(async ({method})=>{
      if (method==='content.purchase') {
        count++
        if(count===1)return cashuQuoteFixture
        if(count===2)throw new Error('Connection lost; original purchase saved')
        return {state:'delivered',owned:true,owned_content_id:item.id,mime_type:'text/plain'}
      }
      return {items:[],attempts:[],attempt:null}
    })
    const first=await open();await first.vm.prepareEcashPay();await first.vm.confirmEcashPay();first.wrapper.unmount()
    const next=await open();expect(next.vm.hasBlockingCashuPurchase).toBe(true)
    await next.vm.payWithLightning();expect(nativePay).not.toHaveBeenCalled()
    await next.vm.prepareEcashPay()
    const requests=vi.mocked(rpcClient.call).mock.calls.filter(([call])=>call.method==='content.purchase')
    expect(requests).toHaveLength(3)
    expect(requests[2]?.[0].params).not.toHaveProperty('consent')
    expect(next.vm.viewerUrl).toContain('/paid-file')
    next.wrapper.unmount()
  })
  it('keeps an unspent Cashu operation until explicit other-rail cancellation is acknowledged', async () => {
    let canceled=false, cancelCalls=0
    vi.mocked(rpcClient.call).mockImplementation(async ({method})=>{
      if(method==='content.purchase')return canceled?{...cashuQuoteFixture,operation_id:'87654321-1234-4234-8234-123456789abc'}:cashuQuoteFixture
      if(method==='content.payment-status')return {attempts:[{operation_id:cashuQuoteFixture.operation_id,state:'intent'}]}
      if(method==='content.cancel-purchase'){
        if(++cancelCalls===1)throw new Error('private seller provider cancellation diagnostic')
        canceled=true;return {state:'cancelled_unspent',operation_id:cashuQuoteFixture.operation_id}
      }
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open();await vm.prepareEcashPay()
    expect(cancelCalls).toBe(0)
    await vm.payWithLightning()
    expect(vm.hasBlockingCashuPurchase).toBe(true)
    expect(vm.lnError).not.toContain('private seller')
    expect(nativePay).not.toHaveBeenCalled()
    await vm.payWithLightning();expect(vm.hasBlockingCashuPurchase).toBe(false)
    expect(cancelCalls).toBe(2)
    await vm.prepareEcashPay();expect(vm.cashuQuote.operation_id).not.toBe(cashuQuoteFixture.operation_id)
    wrapper.unmount()
  })
  it('does not trust provider diagnostics returned inside a successful Cashu RPC response', async () => {
    vi.mocked(rpcClient.call).mockImplementation(async ({method})=>{
      if(method==='content.purchase')return {state:'unknown',error:'private seller mint and wallet diagnostic'}
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open();await vm.prepareEcashPay()
    expect(vm.purchaseError).toContain('Payment is processing')
    expect(vm.purchaseError).not.toContain('private seller')
    wrapper.unmount()
  })
  it('recovers a node-owned Cashu purchase on explicit Cashu selection without a second spend', async () => {
    vi.mocked(rpcClient.call).mockImplementation(async ({method})=>{
      if(method==='content.payment-status')return {attempts:[{operation_id:cashuQuoteFixture.operation_id,state:'token_prepared_settlement_unconfirmed'}]}
      if(method==='content.purchase')return {state:'delivered',owned:true,owned_content_id:item.id,mime_type:'text/plain'}
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.payment-status')).toBe(false)
    await vm.prepareEcashPay()
    expect(nativePay).not.toHaveBeenCalled()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.invoice-create')).toBe(false)
    expect(vm.viewerUrl).toContain('/paid-file')
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([call])=>call.method==='content.purchase')[0]?.[0].params).not.toHaveProperty('consent')
    wrapper.unmount()
  })
})

describe('Malformed browser Cashu marker recovery', () => {
  const marker='peer-file-cashu:peer.onion:paid-file'
  it('queries node-owned state without consent, archives the malformed marker and restores the authoritative quote', async () => {
    localStorage.setItem(marker,'{original broken marker')
    const {wrapper,vm}=await open()
    expect(vm.cashuRecoveryError).toBe(true)
    await vm.prepareEcashPay()
    expect(localStorage.getItem(`${marker}:unreadable`)).toBe('{original broken marker')
    expect(JSON.parse(localStorage.getItem(marker)!)).toMatchObject({quote:cashuQuoteFixture,dispatched:false})
    expect(vm.cashuRecoveryError).toBe(false)
    expect(vm.hasBlockingCashuPurchase).toBe(true)
    const calls=vi.mocked(rpcClient.call).mock.calls.filter(([call])=>call.method==='content.purchase')
    expect(calls).toHaveLength(1)
    expect(calls[0]?.[0].params).not.toHaveProperty('consent')
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('keeps original malformed data and all replacement methods blocked when node recovery is unavailable', async () => {
    localStorage.setItem(marker,'{original broken marker')
    vi.mocked(rpcClient.call).mockImplementation(async ({method})=>{
      if(method==='content.purchase')throw new Error('Node purchase journal is unavailable')
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open();await vm.prepareEcashPay();await vm.payWithLightning()
    expect(localStorage.getItem(marker)).toBe('{original broken marker')
    expect(localStorage.getItem(`${marker}:unreadable`)).toBeNull()
    expect(vm.hasBlockingCashuPurchase).toBe(true)
    expect(vm.purchaseError).toContain('check the original attempt before paying again')
    expect(vm.purchaseError).not.toContain('journal is unavailable')
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})


describe('External invoice recovery retains terminal settlement', () => {
  it('reopening a paid invoice QR never downgrades the receipt or requests another invoice', async () => {
    const settled = { bolt11: 'ln-original', payment_hash: hash, price_sats: 5, state: 'succeeded' }
    localStorage.setItem(receiptKey, JSON.stringify(settled))
    const { wrapper, vm } = await open()
    await vm.payWithInvoice()
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject(settled)
    expect(vm.lnReceipt.state).toBe('succeeded')
    expect(vi.mocked(rpcClient.call).mock.calls.some(([v]) => v.method === 'content.invoice-create')).toBe(false)
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})


describe('Durable external invoice ownership', () => {
  it('recovers a browser-lost external invoice only after choosing the Lightning QR', async()=>{
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>args.method==='content.invoice-create'?{operation_id:'11111111-1111-4111-8111-111111111111',price_sats:5,external_exposure:true,payment_hash:hash,bolt11:'ln-original'}:original(args))
    const {wrapper,vm}=await open()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([v])=>v.method==='content.invoice-attempt')).toBe(false)
    await vm.payWithInvoice()
    expect(vm.hasBlockingLightningReceipt).toBe(true)
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({bolt11:'ln-original',external_exposure:true})
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([v])=>v.method==='content.invoice-create')).toHaveLength(1)
    expect(vi.mocked(rpcClient.call).mock.calls.some(([v])=>['content.invoice-pay','lnd.sendcoins','content.purchase'].includes(v.method))).toBe(false)
    wrapper.unmount()
  })
  it('local LND failure cannot release an externally displayed invoice',async()=>{
    localStorage.setItem(receiptKey,JSON.stringify({bolt11:'ln-external',payment_hash:hash,price_sats:5,origin:'native',external_exposure:true,state:'pending'}))
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>args.method==='lnd.paymentstatus'?{status:'failed'}:args.method==='content.invoice-status'?{paid:false,state:'open',can_switch_method:false,retired_unallocated:false}:original(args))
    const {wrapper,vm}=await open();await vm.payWithLightning()
    expect(vm.hasBlockingLightningReceipt).toBe(true);expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('never pays an external invoice from the node wallet when payment status is unclear',async()=>{
    localStorage.setItem(receiptKey,JSON.stringify({operation_id:'11111111-1111-4111-8111-111111111111',bolt11:'ln-external',payment_hash:hash,price_sats:5,origin:'external',external_exposure:true,state:'pending'}))
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>args.method==='lnd.paymentstatus'?{status:'unknown'}:args.method==='content.invoice-status'?{paid:false,state:'unknown'}:original(args))
    const {wrapper,vm}=await open()
    await vm.payWithLightning()
    expect(vm.lnError).toContain('invoice belongs to your other wallet')
    expect(vi.mocked(rpcClient.call).mock.calls.some(([v])=>v.method==='content.invoice-pay')).toBe(false)
    expect(nativePay).not.toHaveBeenCalled()
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({external_exposure:true,state:'pending'})
    wrapper.unmount()
  })
  it('keeps an external invoice after Close and checks settlement only after the sent action',async()=>{
    localStorage.setItem(receiptKey,JSON.stringify({operation_id:'11111111-1111-4111-8111-111111111111',bolt11:'ln-external',payment_hash:hash,price_sats:5,origin:'external',external_exposure:true,state:'pending'}))
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>args.method==='content.invoice-recover'?{operation_id:'11111111-1111-4111-8111-111111111111',bolt11:'ln-external',payment_hash:hash,price_sats:5,external_exposure:true,paid:true,state:'settled'}:original(args))
    const {wrapper,vm}=await open();vm.closePayModal();vm.openPayModal(item);await vm.payWithInvoice()
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({state:'pending'})
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.invoice-recover')).toBe(false)
    vm.qrTab='lightning'
    await vm.checkExternalPayment()
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({state:'succeeded'})
    expect(vi.mocked(rpcClient.call).mock.calls.find(([call])=>call.method==='content.invoice-recover')?.[0].params).toMatchObject({operation_id:'11111111-1111-4111-8111-111111111111'})
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.invoice-cancel')).toBe(false)
    expect(vm.hasBlockingLightningReceipt).toBe(true);expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})


describe('Succeeded invoice reconciliation',()=>{
  it('retains a succeeded browser receipt when node invoice metadata has not reached settled yet',async()=>{
    const operation='11111111-1111-4111-8111-111111111111'
    localStorage.setItem(receiptKey,JSON.stringify({operation_id:operation,payment_hash:hash,price_sats:5,origin:'native',external_exposure:false,state:'succeeded'}))
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>args.method==='content.invoice-attempt'?{attempt:{operation_id:operation,price_sats:5,external_exposure:false,status:{payment_hash:hash,bolt11:null,state:'issued',can_switch_method:false,retired_unallocated:false}}}:original(args))
    const {wrapper,vm}=await open()
    expect(vm.lnReceipt.state).toBe('succeeded')
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({state:'succeeded'})
    expect(vm.hasBlockingLightningReceipt).toBe(true)
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('restores node-proven success on explicit Lightning selection after browser storage is lost',async()=>{
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>args.method==='content.invoice-create'?{operation_id:'11111111-1111-4111-8111-111111111111',price_sats:5,external_exposure:false,payment_hash:hash,paid:true}:original(args))
    const {wrapper,vm}=await open()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([v])=>v.method==='content.invoice-attempt')).toBe(false)
    await vm.payWithLightning()
    expect(vm.lnReceipt.state).toBe('succeeded')
    expect(vm.hasBlockingLightningReceipt).toBe(true)
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({state:'succeeded',payment_hash:hash})
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([v])=>v.method==='content.invoice-create')).toHaveLength(1)
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})


describe('Damaged supplemental invoice receipt',()=>{
  it('reconciles only from an authoritative saved node operation and preserves the damaged bytes',async()=>{
    localStorage.setItem(receiptKey,'{damaged receipt')
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>args.method==='content.invoice-attempt'?{attempt:{operation_id:'11111111-1111-4111-8111-111111111111',price_sats:5,external_exposure:true,status:{payment_hash:hash,bolt11:'ln-original',state:'issued',can_switch_method:false,retired_unallocated:false}}}:original(args))
    const {wrapper,vm}=await open()
    expect(localStorage.getItem(`${receiptKey}:unreadable`)).toBeNull()
    await vm.payWithLightning()
    expect(localStorage.getItem(`${receiptKey}:unreadable`)).toBe('{damaged receipt')
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({payment_hash:hash,state:'pending',external_exposure:true})
    expect(vm.lnReceiptReadError).toBe(false)
    expect(vm.hasBlockingLightningReceipt).toBe(true)
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('retains damaged bytes and blocks replacement if the original node lookup fails',async()=>{
    localStorage.setItem(receiptKey,'{damaged receipt')
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>{if(args.method==='content.invoice-attempt')throw Error('Original journal unavailable');return original(args)})
    const {wrapper,vm}=await open();await vm.payWithLightning()
    expect(localStorage.getItem(receiptKey)).toBe('{damaged receipt')
    expect(localStorage.getItem(`${receiptKey}:unreadable`)).toBeNull()
    expect(vm.hasBlockingLightningReceipt).toBe(true)
    expect(nativePay).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})


it('recovers an incomplete original invoice on explicit retry without paying or exposing its BOLT11',async()=>{
  vi.useFakeTimers()
  try {
  let recovered=false
  const operation='11111111-1111-4111-8111-111111111111'
  const original=vi.mocked(rpcClient.call).getMockImplementation()!
  vi.mocked(rpcClient.call).mockImplementation(async args=>{
    if(args.method==='content.invoice-attempt')return {attempt:{operation_id:operation,price_sats:5,external_exposure:false,status:recovered?{payment_hash:hash,bolt11:null,state:'issued',can_switch_method:false,retired_unallocated:false}:null}}
    if(args.method==='content.invoice-create'){
      if((args.params as any)?.operation_id===operation){recovered=true;return {operation_id:operation,state:'open',payment_hash:hash,price_sats:5,external_exposure:false}}
      return {operation_id:operation,state:'unknown'}
    }
    return original(args)
  })
  const {wrapper,vm}=await open();expect(vm.lnReceiptReadError).toBe(false)
  await vm.payWithLightning()
  expect(vm.lnReceiptReadError).toBe(true)
  expect(nativePay).not.toHaveBeenCalled()
  await vm.payWithLightning()
  expect(vm.lnReceiptReadError).toBe(false)
  expect(vi.mocked(rpcClient.call).mock.calls.filter(([call])=>call.method==='content.invoice-create')[1]?.[0].params).toEqual({onion:'peer.onion',content_id:item.id,operation_id:operation,external_exposure:false})
  expect(nativePay).not.toHaveBeenCalled();expect(vm.invoiceData).toBeNull()
  expect(vm.lnReceipt).toMatchObject({operation_id:operation,state:'pending',external_exposure:false})
  wrapper.unmount()
  } finally { vi.useRealTimers() }
})

describe('Explicit retry of a confirmed native-only failure',()=>{
  const oldOperation='11111111-1111-4111-8111-111111111111'
  const nextOperation='22222222-2222-4222-8222-222222222222'
  const nextHash='b'.repeat(64)
  it('does not retry on reopen; the explicit action pays only the new node-owned operation',async()=>{
    localStorage.setItem(receiptKey,JSON.stringify({operation_id:oldOperation,payment_hash:hash,price_sats:5,origin:'native',external_exposure:false,state:'failed'}))
    const original=vi.mocked(rpcClient.call).getMockImplementation()!
    vi.mocked(rpcClient.call).mockImplementation(async args=>args.method==='content.invoice-retry-native'?{operation_id:nextOperation,payment_hash:nextHash,price_sats:5,external_exposure:false,state:'open'}:original(args))
    download.mockResolvedValue({error:'Delivery still pending'})
    const {wrapper,vm}=await open()
    expect(nativePay).not.toHaveBeenCalled()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.invoice-retry-native')).toBe(false)
    await vm.retryNativeLightning()
    expect(vi.mocked(rpcClient.call).mock.calls.find(([call])=>call.method==='content.invoice-retry-native')![0].params).toMatchObject({operation_id:oldOperation,price_sats:5})
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([call])=>call.method==='content.invoice-pay').map(([call])=>call.params)).toEqual([{onion:'peer.onion',content_id:item.id,operation_id:nextOperation}])
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toMatchObject({operation_id:nextOperation,payment_hash:nextHash,state:'succeeded'})
    wrapper.unmount()
  })
  it('does not create a native retry for an invoice exposed to another wallet',async()=>{
    localStorage.setItem(receiptKey,JSON.stringify({operation_id:oldOperation,payment_hash:hash,price_sats:5,bolt11:'ln-external',origin:'external',external_exposure:true,state:'failed'}))
    const {wrapper,vm}=await open();await vm.retryNativeLightning()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.invoice-retry-native')).toBe(false)
    expect(nativePay).not.toHaveBeenCalled();wrapper.unmount()
  })
  it('a late failed reply from the old attempt cannot overwrite a replacement created in another window',async()=>{
    let resolve!: (value:unknown)=>void
    nativePay.mockImplementation(async()=>await new Promise(value=>{resolve=value}))
    const {wrapper,vm}=await open();const old=vm.payWithLightning();await flushPromises()
    expect(resolve).toBeTypeOf('function')
    const replacement={operation_id:nextOperation,payment_hash:nextHash,price_sats:5,origin:'native',external_exposure:false,state:'pending'}
    localStorage.setItem(receiptKey,JSON.stringify(replacement))
    resolve({status:'failed',failure_reason:'Old attempt failed'})
    await old
    expect(JSON.parse(localStorage.getItem(receiptKey)!)).toEqual(replacement)
    expect(vm.lnReceipt.operation_id).toBe(nextOperation)
    expect(vm.lnError).not.toContain('Old attempt failed')
    wrapper.unmount()
  })
})


describe('Supported peer-file ecash choices', () => {
  it('never selects or spends Fedimint even when funded, including stale callbacks', async () => {
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'wallet.ecash-balance') return { cashu_sats: 0, fedimint_sats: 1000 }
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    vm.openPayModal({ ...item, access: { paid: { price_sats: 5, accepted: ['fedimint'] } } })
    await flushPromises()
    expect(wrapper.text()).toContain('Fedimint file purchases are temporarily unavailable')
    expect(wrapper.findAll('button').some(button => button.text().includes('Pay from this node’s ecash wallet'))).toBe(false)
    await vm.prepareEcashPay()
    expect(vm.ecashPlan.chosen).toBeNull()
    expect(vm.ecashPlan.fedimint).toBe(1000)
    await vm.selectEcashBackend('fedimint')
    expect(vm.ecashPlan.chosen).toBeNull()
    vm.ecashPlan.chosen = 'fedimint'
    await vm.confirmEcashPay()
    expect(vm.purchaseError).toContain('Fedimint file purchases are temporarily unavailable')
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => ['content.download-peer-paid', 'content.purchase'].includes(call.method))).toBe(false)
    wrapper.unmount()
  })

  it('does not offer or spend Ark even when its wallet alone covers the file', async () => {
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'wallet.ecash-balance') return { cashu_sats: 0, fedimint_sats: 0, ark_sats: 1000 }
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    vm.openPayModal({ ...item, access: { paid: { price_sats: 5, accepted: ['fedimint'] } } })
    await flushPromises()
    await vm.prepareEcashPay()
    expect(vm.ecashPlan.chosen).toBeNull()
    expect(vm.ecashPlan.total).toBe(0)
    expect(vm.purchaseError).toContain('Ark cannot pay for peer files yet')
    expect(wrapper.findAll('button').some(button => button.text().includes('Ark'))).toBe(false)
    await vm.selectEcashBackend('ark')
    expect(vm.ecashPlan.chosen).toBeNull()
    // A stale or injected unsupported selection must also fail before RPC.
    vm.ecashPlan.chosen = 'ark'
    await vm.confirmEcashPay()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => call.method === 'content.download-peer-paid')).toBe(false)
    wrapper.unmount()
  })
})


describe('Unknown on-chain verification', () => {
  it('shows safe verification guidance without provider diagnostics, downloading, paying or creating another address', async () => {
    vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
      if (method === 'content.onchain-recover') throw Error('private seller chain provider and address diagnostic')
      return { items: [], attempts: [], attempt: null }
    })
    const { wrapper, vm } = await open()
    await vm.pollOnchain('original-address')
    expect(vm.lnError).toContain('check the original attempt before paying again')
    expect(vm.lnError).not.toContain('private seller')
    const calls = vi.mocked(rpcClient.call).mock.calls.map(([call]) => call.method)
    expect(calls).not.toContain('content.download-peer-onchain')
    expect(calls).not.toContain('content.request-onchain')
    expect(calls).not.toContain('lnd.sendcoins')
    wrapper.unmount()
  })
})


describe('Original on-chain transaction confirmation and callback ownership',()=>{
  const chainItem={...item,access:{paid:{price_sats:546,accepted:['onchain','lightning','ecash']}}}
  const prepared={...onchainFixture,phase:'plan_prepared',fee_sats:142,max_fee_sats:1000,plan_sha256:'c'.repeat(64),template_sha256:null}
  it('reviews the saved fee before a separate confirmation and never calls sendcoins',async()=>{
    vi.mocked(rpcClient.call).mockImplementation(async({method})=>{
      if(method==='content.onchain-create')return {...onchainFixture,phase:'offer_prepared'}
      if(method==='content.onchain-prepare')return prepared
      if(method==='content.onchain-pay')throw Error('Lost publish reply; recover original')
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open();vm.openPayModal(chainItem);await flushPromises()
    await vm.payOnchain()
    expect(vm.onchainAttempt.fee_sats).toBe(142)
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c])=>c.method==='content.onchain-pay')).toBe(false)
    await vm.payOnchain()
    expect(vi.mocked(rpcClient.call).mock.calls.find(([c])=>c.method==='content.onchain-pay')![0].params).toMatchObject({operation_id:prepared.operation_id,plan_sha256:prepared.plan_sha256})
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c])=>c.method==='lnd.sendcoins')).toBe(false)
    expect(vm.onchainAttempt.operation_id).toBe(prepared.operation_id);wrapper.unmount()
  })
  it('does not prepare or send after a delayed create reply outlives its modal',async()=>{
    let finish!:(v:unknown)=>void
    vi.mocked(rpcClient.call).mockImplementation(async({method})=>method==='content.onchain-create'?await new Promise(resolve=>{finish=resolve}):{items:[],attempts:[],attempt:null})
    const {wrapper,vm}=await open();vm.openPayModal(chainItem);await flushPromises()
    const pending=vm.payOnchain();await flushPromises();expect(finish).toBeTypeOf('function')
    vm.closePayModal();vm.openPayModal({...chainItem,id:'other'});await flushPromises();finish(onchainFixture);await pending
    expect(vm.onchainAttempt).toBeNull()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c])=>['content.onchain-prepare','content.onchain-pay','lnd.sendcoins'].includes(c.method))).toBe(false)
    wrapper.unmount()
  })
  it('reloads original state and blocks replacement rails without paying automatically',async()=>{
    vi.mocked(rpcClient.call).mockImplementation(async({method})=>method==='content.onchain-create'?{...onchainFixture,phase:'address_requested'}:{items:[],attempts:[],attempt:null})
    const {wrapper,vm}=await open();vm.openPayModal(chainItem);await flushPromises()
    expect(vm.onchainAttempt).toBeNull()
    await vm.payOnchain()
    expect(vm.onchainAttempt.operation_id).toBe(onchainFixture.operation_id)
    await vm.payWithLightning();await vm.prepareEcashPay()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c])=>['content.invoice-create','content.purchase','content.onchain-pay','lnd.sendcoins'].includes(c.method))).toBe(false)
    wrapper.unmount()
  })
})

describe('Cancel only provably unallocated on-chain operations',()=>{
  const unallocated={...onchainFixture,phase:'address_requested',network:null}
  const retired={...unallocated,retired_unallocated:true,can_switch_method:true}
  it('unlocks other rails only after matching terminal seller acknowledgement',async()=>{
    vi.mocked(rpcClient.call).mockImplementation(async({method})=>{
      if(method==='content.onchain-create')return unallocated
      if(method==='content.onchain-cancel')return retired
      if(method==='wallet.ecash-balance')return {cashu_sats:10,fedimint_sats:0}
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open();vm.openPayModal({...item,access:{paid:{price_sats:546,accepted:['onchain','ecash']}}});await vm.payOnchain()
    expect(vm.onchainAttempt.operation_id).toBe(unallocated.operation_id)
    await vm.cancelOriginalOnchain()
    expect(vm.onchainAttempt).toBeNull()
    await vm.prepareEcashPay()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c])=>c.method==='wallet.ecash-balance')).toBe(true)
    expect(vi.mocked(rpcClient.call).mock.calls.filter(([c])=>c.method==='content.onchain-create')).toHaveLength(1)
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c])=>['content.onchain-pay','lnd.sendcoins'].includes(c.method))).toBe(false)
    wrapper.unmount()
  })
  it('keeps an unknown allocation blocked after cancellation fails',async()=>{
    vi.mocked(rpcClient.call).mockImplementation(async({method})=>{
      if(method==='content.onchain-create')return unallocated
      if(method==='content.onchain-cancel')throw Error('Original address allocation was dispatched; recover it')
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open();vm.openPayModal({...item,access:{paid:{price_sats:546,accepted:['onchain','lightning']}}});await vm.payOnchain();await vm.cancelOriginalOnchain();await vm.payWithLightning()
    expect(vm.onchainAttempt.operation_id).toBe(unallocated.operation_id)
    expect(vi.mocked(rpcClient.call).mock.calls.some(([c])=>c.method==='content.invoice-create')).toBe(false)
    wrapper.unmount()
  })
  it('cannot clear another selection after an old cancellation reply arrives',async()=>{
    let finish!:(v:unknown)=>void
    const other={...unallocated,operation_id:'33333333-3333-4333-8333-333333333333'}
    vi.mocked(rpcClient.call).mockImplementation(async({method,params})=>{
      if(method==='content.onchain-create')return (params as {content_id:string}).content_id==='other'?other:unallocated
      if(method==='content.onchain-cancel')return await new Promise(resolve=>{finish=resolve})
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open();vm.openPayModal({...item,access:{paid:{price_sats:546,accepted:['onchain','lightning']}}});await vm.payOnchain();const cancel=vm.cancelOriginalOnchain();await flushPromises()
    expect(finish).toBeTypeOf('function');vm.closePayModal();vm.openPayModal({...item,id:'other',access:{paid:{price_sats:546,accepted:['onchain','lightning']}}});await vm.payOnchain()
    finish(retired);await cancel
    expect(vm.onchainAttempt.operation_id).toBe(other.operation_id)
    wrapper.unmount()
  })
})


describe('Unallocated two-phase on-chain review',()=>{
  it('lets an insufficient-funds review cancel before any Pay or address exposure',async()=>{
    const offer={...onchainFixture,phase:'offer_prepared'}
    vi.mocked(rpcClient.call).mockImplementation(async({method})=>{
      if(method==='content.onchain-create')return offer
      if(method==='content.onchain-prepare')throw Error('Insufficient confirmed funds; no seller address or inputs allocated')
      if(method==='content.onchain-cancel')return {...offer,retired_unallocated:true,can_switch_method:true}
      if(method==='wallet.ecash-balance')return {cashu_sats:1000,fedimint_sats:0}
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open();vm.openPayModal({...item,access:{paid:{price_sats:546,accepted:['onchain','ecash']}}});await flushPromises()
    await vm.payOnchain();expect(vm.lnError).toContain('Insufficient confirmed funds')
    expect(vm.onchainAttempt.operation_id).toBe(offer.operation_id)
    await vm.cancelOriginalOnchain();expect(vm.onchainAttempt).toBeNull()
    await vm.prepareEcashPay()
    const calls=vi.mocked(rpcClient.call).mock.calls.map(([call])=>call.method)
    expect(calls).toContain('wallet.ecash-balance')
    for(const forbidden of ['content.onchain-pay','content.onchain-expose','lnd.sendcoins'])expect(calls).not.toContain(forbidden)
    wrapper.unmount()
  })
})

describe('Rejected Cashu quote', () => {
  it('shows insufficient balance without claiming a payment occurred or dispatching consent', async () => {
    vi.mocked(rpcClient.call).mockImplementation(async ({method}) => {
      if (method === 'content.purchase') throw new Error("No spendable balance at the seller's mint; no intent was created")
      return {items:[],attempts:[],attempt:null}
    })
    const {wrapper,vm}=await open();await vm.prepareEcashPay()
    expect(vm.purchaseError).toBe('Your Cashu wallet has no spendable balance for this seller. Choose another payment method.')
    expect(vm.hasBlockingCashuPurchase).toBe(false)
    const calls=vi.mocked(rpcClient.call).mock.calls.filter(([call])=>call.method==='content.purchase')
    expect(calls).toHaveLength(1);expect(calls[0]?.[0].params).not.toHaveProperty('consent')
    expect(nativePay).not.toHaveBeenCalled();wrapper.unmount()
  })
})

describe('Automatic saved payment delivery', () => {
  it('shows payment choices without checking saved purchases first', async () => {
    const {wrapper,vm}=await open()
    expect(wrapper.text()).toContain('Pay with my Lightning node')
    expect(wrapper.text()).not.toContain('Checking payment…')
    expect(nativePay).not.toHaveBeenCalled()
    expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>['content.payment-status','content.invoice-attempt','content.onchain-attempt'].includes(call.method))).toBe(false)
    expect(vm.paymentLookupPending).toBe(false)
    wrapper.unmount()
  })

  it.each([false,true])('resumes a settled Cashu purchase without consent or another payment (unreadable marker: %s)', async unreadable => {
    vi.useFakeTimers()
    try {
      if (unreadable) localStorage.setItem('peer-file-cashu:peer.onion:paid-file','{broken original marker')
      vi.mocked(rpcClient.call).mockImplementation(async ({method}) => {
        if (method === 'content.payment-status') return {attempts:[{operation_id:cashuQuoteFixture.operation_id,state:'settled_delivery_pending'}]}
        if (method === 'content.purchase') return {state:'delivered',owned:true,owned_content_id:item.id,mime_type:item.mime_type}
        return {items:[],attempts:[],attempt:null}
      })
      const {wrapper,vm}=await open()
      expect(wrapper.text()).toContain('Pay with my Lightning node')
      expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.payment-status')).toBe(false)
      await vm.prepareEcashPay();await flushPromises()
      expect(vm.viewerUrl).toContain('/paid-file')
      const calls=vi.mocked(rpcClient.call).mock.calls.filter(([call])=>call.method==='content.purchase')
      expect(calls).toHaveLength(1);expect(calls[0]?.[0].params).not.toHaveProperty('consent')
      expect(nativePay).not.toHaveBeenCalled();wrapper.unmount()
    } finally { vi.useRealTimers() }
  })
})

describe('Automatic continuation isolation', () => {
  const invoiceId = '11111111-1111-4111-8111-111111111111'
  it('retries confirmed Lightning delivery on explicit action without another invoice or wallet payment', async () => {
    vi.useFakeTimers()
    try {
      localStorage.setItem(receiptKey, JSON.stringify({operation_id:invoiceId,payment_hash:hash,price_sats:5,state:'succeeded',origin:'native',external_exposure:false}))
      let downloads = 0
      vi.mocked(rpcClient.call).mockImplementation(async ({method}) => {
        if(method === 'content.invoice-recover') return {paid:true,state:'settled'}
        if(method === 'content.invoice-download') {
          if (++downloads === 1) throw Error('temporary transport failure')
          return {owned:true,owned_content_id:item.id,mime_type:item.mime_type}
        }
        return {items:[],attempts:[],attempt:null}
      })
      const {wrapper,vm} = await open()
      await vm.payWithLightning()
      expect(vm.viewerUrl).toBeNull()
      await vm.payWithLightning()
      expect(vm.viewerUrl).toContain('/paid-file')
      const calls=vi.mocked(rpcClient.call).mock.calls.map(([call])=>call)
      expect(calls.filter(call=>call.method==='content.invoice-download')).toHaveLength(2)
      expect(calls.filter(call=>call.method==='content.invoice-recover').every(call=>(call.params as any).operation_id===invoiceId)).toBe(true)
      expect(calls.some(call=>['content.invoice-pay','content.invoice-create','content.invoice-retry-native','lnd.payinvoice'].includes(call.method))).toBe(false)
      wrapper.unmount()
    } finally { vi.useRealTimers() }
  })
  it('reconciles a lost original invoice reply by its existing operation ID without payment', async () => {
    vi.useFakeTimers()
    try {
      let reconciled = false
      vi.mocked(rpcClient.call).mockImplementation(async ({method,params}) => {
        if(method === 'content.invoice-create') {
          if ((params as any).operation_id === invoiceId) { reconciled=true;return {operation_id:invoiceId,payment_hash:hash,price_sats:5,external_exposure:false} }
          return {operation_id:invoiceId,state:'unknown'}
        }
        if(method === 'content.invoice-attempt' && reconciled) return {attempt:{operation_id:invoiceId,price_sats:5,external_exposure:false,status:{payment_hash:hash,bolt11:'ln-test',state:'settled',can_switch_method:false}}}
        if(method === 'content.invoice-recover') return {paid:true,state:'settled'}
        if(method === 'content.invoice-download') return {owned:true,owned_content_id:item.id,mime_type:item.mime_type}
        return {items:[],attempts:[],attempt:null}
      })
      const {wrapper,vm}=await open();await vm.payWithLightning()
      await vi.advanceTimersByTimeAsync(10000);await flushPromises()
      expect(vm.viewerUrl).toContain('/paid-file')
      const calls=vi.mocked(rpcClient.call).mock.calls.map(([call])=>call)
      const creates=calls.filter(call=>call.method==='content.invoice-create')
      expect(creates).toHaveLength(2);expect(creates[1]?.params).toMatchObject({operation_id:invoiceId,external_exposure:false})
      expect(calls.some(call=>['content.invoice-pay','content.invoice-retry-native','lnd.payinvoice'].includes(call.method))).toBe(false)
      wrapper.unmount()
    } finally { vi.useRealTimers() }
  })
  it('recovers an external invoice lost reply with its original external marker and no status polling', async () => {
    vi.useFakeTimers()
    try {
      const calls: Array<{method:string;params:unknown}> = []
      vi.mocked(rpcClient.call).mockImplementation(async ({method,params}) => {
        calls.push({method,params})
        if (method === 'content.invoice-create') return {operation_id:invoiceId,state:'unknown'}
        if (method === 'content.invoice-attempt') return {attempt:{operation_id:invoiceId,price_sats:5,external_exposure:true,status:{payment_hash:hash,bolt11:'ln-test',state:'issued'}}}
        return {items:[],attempts:[],attempt:null}
      })
      const {wrapper,vm} = await open()
      await vm.payWithInvoice()
      expect(vm.invoiceData?.bolt11).toBe('ln-test')
      const creates=calls.filter(call=>call.method==='content.invoice-create')
      expect(creates).toHaveLength(1)
      expect(creates[0]?.params).toMatchObject({external_exposure:true})
      expect(calls.filter(call=>call.method==='content.invoice-attempt')).toHaveLength(1)
      expect(calls.some(call=>['content.invoice-recover','content.invoice-pay','content.invoice-status','content.onchain-recover'].includes(call.method))).toBe(false)
      await vi.advanceTimersByTimeAsync(15000)
      expect(calls.filter(call=>call.method==='content.invoice-create')).toHaveLength(1)
      vm.closePayModal(); vm.openPayModal(item)
      await vm.payWithInvoice()
      expect(calls.filter(call=>call.method==='content.invoice-create')).toHaveLength(1)
      expect(calls.filter(call=>call.method==='content.invoice-recover')).toHaveLength(0)
      wrapper.unmount()
    } finally {vi.useRealTimers()}
  })
  it('does not loop seller invoice creation when a lost reply has no local invoice yet', async () => {
    vi.useFakeTimers()
    try {
      const calls:string[]=[]
      vi.mocked(rpcClient.call).mockImplementation(async ({method})=>{
        calls.push(method)
        if(method==='content.invoice-create')return {operation_id:invoiceId,state:'unknown'}
        if(method==='content.invoice-attempt')return {attempt:{operation_id:invoiceId,price_sats:5,external_exposure:true,status:null}}
        return {items:[],attempts:[],attempt:null}
      })
      const {wrapper,vm}=await open()
      await vm.payWithInvoice()
      await vi.advanceTimersByTimeAsync(30000);await flushPromises()
      expect(calls.filter(method=>method==='content.invoice-create')).toHaveLength(1)
      expect(calls.filter(method=>method==='content.invoice-attempt')).toHaveLength(1)
      expect(calls.some(method=>['content.invoice-recover','content.invoice-status','content.invoice-pay'].includes(method))).toBe(false)
      expect(vm.invoiceOperationId).toBe(invoiceId)
      wrapper.unmount()
    } finally {vi.useRealTimers()}
  })
  it('does not automatically continue a canceled Cashu authorization', async () => {
    vi.useFakeTimers()
    try {
      vi.mocked(rpcClient.call).mockImplementation(async ({method,params})=>{
        if(method==='content.purchase') {
          if ((params as any).consent) throw Error('Authorization cancelled')
          return cashuQuoteFixture
        }
        return {items:[],attempts:[],attempt:null}
      })
      const {wrapper,vm}=await open();await vm.prepareEcashPay();await vm.confirmEcashPay()
      expect(vm.purchaseError).toBe('Payment cancelled.')
      await vi.advanceTimersByTimeAsync(15000);await flushPromises()
      expect(vi.mocked(rpcClient.call).mock.calls.filter(([call])=>call.method==='content.purchase')).toHaveLength(2)
      expect(nativePay).not.toHaveBeenCalled();wrapper.unmount()
    } finally { vi.useRealTimers() }
  })
  it('does not carry a pending Cashu payment into another selected file', async () => {
    vi.useFakeTimers()
    try {
      vi.mocked(rpcClient.call).mockImplementation(async ({method,params})=>{
        if(method==='content.payment-status' && (params as any).content_id===item.id)return {attempts:[{operation_id:cashuQuoteFixture.operation_id,state:'settled_delivery_pending'}]}
        return {items:[],attempts:[],attempt:null}
      })
      const {wrapper,vm}=await open();vm.openPayModal({...item,id:'other-file'});await flushPromises()
      await vi.advanceTimersByTimeAsync(15000);await flushPromises()
      expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.purchase')).toBe(false)
      expect(vm.payItem.id).toBe('other-file');wrapper.unmount()
    } finally { vi.useRealTimers() }
  })
  it('keeps an old quote reply from changing a newly selected explicit Cashu recovery', async () => {
    vi.useFakeTimers()
    try {
      let finish!:(value:unknown)=>void
      vi.mocked(rpcClient.call).mockImplementation(async ({method,params})=>{
        const id=(params as any)?.content_id
        if(method==='content.purchase' && id===item.id)return await new Promise(resolve=>{finish=resolve})
        if(method==='content.payment-status' && id==='other-file')return {attempts:[{operation_id:'87654321-1234-4234-8234-123456789abc',state:'settled_delivery_pending'}]}
        if(method==='content.purchase' && id==='other-file')return {state:'delivered',owned:true,owned_content_id:'other-file',mime_type:item.mime_type}
        return {items:[],attempts:[],attempt:null}
      })
      const {wrapper,vm}=await open();const previous=vm.prepareEcashPay();await flushPromises()
      vm.openPayModal({...item,id:'other-file'});await flushPromises()
      finish(cashuQuoteFixture);await previous
      expect(vm.viewerUrl).toBeNull()
      await vm.prepareEcashPay();await flushPromises()
      expect(vm.viewerUrl).toContain('/other-file')
      expect(nativePay).not.toHaveBeenCalled();wrapper.unmount()
    } finally { vi.useRealTimers() }
  })
})

it('closes an incomplete invoice request locally without a cancellation or wallet send', async () => {
  const id='11111111-1111-4111-8111-111111111111'
  vi.mocked(rpcClient.call).mockImplementation(async ({method})=>{
    if(method==='content.invoice-create')return {operation_id:id,price_sats:5,external_exposure:true,state:'open'}
    return {items:[],attempts:[],attempt:null}
  })
  const {wrapper,vm}=await open()
  expect(vi.mocked(rpcClient.call).mock.calls.some(([call])=>call.method==='content.invoice-attempt')).toBe(false)
  await vm.payWithInvoice()
  expect(vm.invoiceOperationId).toBe(id)
  vm.closePayModal()
  expect(vm.payItem).toBeNull()
  const calls=vi.mocked(rpcClient.call).mock.calls.map(([call])=>call)
  expect(calls.filter(call=>call.method==='content.invoice-create')).toHaveLength(1)
  expect(calls.some(call=>['content.invoice-cancel','content.invoice-pay','lnd.sendcoins'].includes(call.method))).toBe(false)
  wrapper.unmount()
})

it('shows an external Lightning QR without preflight checking another wallet', async () => {
  const { wrapper, vm } = await open()
  vm.cashuRecoveryError = true
  vm.openQrPay()
  expect(vm.invoiceWaiting).toBe(true)
  await vi.waitFor(()=>expect(vm.invoiceWaiting).toBe(false))
  expect(vm.invoiceWaiting).toBe(false)
  expect(vm.invoiceData?.bolt11).toBe('ln-test')
  expect(vi.mocked(rpcClient.call).mock.calls.filter(([v]) => v.method === 'content.invoice-create')).toHaveLength(1)
  expect(vi.mocked(rpcClient.call).mock.calls.some(([v]) => ['content.payment-status','content.invoice-pay','content.purchase'].includes(v.method))).toBe(false)
  expect(nativePay).not.toHaveBeenCalled()
  wrapper.unmount()
})

it('clears a stale in-memory Cashu block after an authoritative empty lookup', async () => {
  const { wrapper, vm } = await open()
  vm.cashuRecoveryRequired = true
  await vm.lookupCashuPurchase('peer.onion', item, vm.paymentGeneration)
  expect(vm.cashuRecoveryRequired).toBe(false)
  wrapper.unmount()
})

it('cancels an unspent Cashu quote before the explicitly chosen Lightning payment', async () => {
  const original = vi.mocked(rpcClient.call).getMockImplementation()!
  vi.mocked(rpcClient.call).mockImplementation(async args => {
    if (args.method === 'content.payment-status') return { attempts: [{operation_id:cashuQuoteFixture.operation_id,state:'intent'}] }
    if (args.method === 'content.cancel-purchase') return {operation_id:cashuQuoteFixture.operation_id,state:'cancelled_unspent'}
    return original(args)
  })
  const {wrapper,vm} = await open()
  expect(nativePay).not.toHaveBeenCalled()
  await vm.payWithLightning()
  const methods = vi.mocked(rpcClient.call).mock.calls.map(([v])=>v.method)
  expect(methods.indexOf('content.cancel-purchase')).toBeLessThan(methods.indexOf('content.invoice-create'))
  expect(nativePay).toHaveBeenCalledTimes(1)
  wrapper.unmount()
})

it('does not cancel a saved Cashu intent merely to display an external Lightning QR', async () => {
  const original = vi.mocked(rpcClient.call).getMockImplementation()!
  vi.mocked(rpcClient.call).mockImplementation(async args => {
    if (args.method === 'content.cancel-purchase') throw Error('lost cancellation reply')
    return original(args)
  })
  const {wrapper,vm} = await open()
  await vm.prepareEcashPay()
  expect(vm.cashuRecoveryRequired).toBe(true)
  vm.openQrPay()
  await vi.waitFor(()=>expect(vm.invoiceWaiting).toBe(false))
  expect(nativePay).not.toHaveBeenCalled()
  expect(vi.mocked(rpcClient.call).mock.calls.filter(([v])=>v.method==='content.invoice-create')).toHaveLength(1)
  expect(vi.mocked(rpcClient.call).mock.calls.some(([v])=>['content.cancel-purchase','content.invoice-pay'].includes(v.method))).toBe(false)
  expect(localStorage.getItem('peer-file-cashu:peer.onion:paid-file')).not.toBeNull()
  wrapper.unmount()
})

it('displays an external on-chain request after a Cashu quote without canceling or sending it', async () => {
  const original = vi.mocked(rpcClient.call).getMockImplementation()!
  vi.mocked(rpcClient.call).mockImplementation(async args => {
    if (args.method === 'content.onchain-expose') return { ...onchainFixture, price_sats: 600, phase:'quoted', external_exposure:true, address:'bc1qexampleaddress' }
    return original(args)
  })
  const { wrapper, vm } = await open()
  vm.payItem = { ...item, access: { paid: { price_sats: 600, accepted: ['ecash', 'lightning', 'onchain'] } } }
  await vm.prepareEcashPay()
  expect(vm.cashuQuote?.operation_id).toBe(cashuQuoteFixture.operation_id)
  vm.backToPaymentChoices()
  vm.openQrPay()
  await vi.waitFor(() => expect(vm.onchainWaiting).toBe(false))
  expect(vm.onchainAttempt?.operation_id).toBe(onchainFixture.operation_id)
  const modal = wrapper.get('.payment-qr-modal')
  const footer = modal.get('.payment-qr-footer')
  const addressCopy = modal.findAll('button').find(button => button.text() === 'Copy')!
  expect(modal.classes()).toContain('overflow-y-auto')
  expect(modal.find('.payment-qr-scroll').exists()).toBe(false)
  expect(addressCopy.element.compareDocumentPosition(footer.element) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  expect(localStorage.getItem('peer-file-cashu:peer.onion:paid-file')).not.toBeNull()
  expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => ['content.cancel-purchase', 'content.payment-status', 'content.onchain-pay', 'content.invoice-pay'].includes(call.method))).toBe(false)
  expect(nativePay).not.toHaveBeenCalled()
  wrapper.unmount()
})

it('never cancels a Cashu quote whose browser payment was dispatched', async () => {
  localStorage.setItem('peer-file-cashu:peer.onion:paid-file', JSON.stringify({version:1,peer:'peer.onion',contentId:item.id,quote:cashuQuoteFixture,dispatched:true}))
  const original = vi.mocked(rpcClient.call).getMockImplementation()!
  vi.mocked(rpcClient.call).mockImplementation(async args => args.method==='content.payment-status' ? {attempts:[{operation_id:cashuQuoteFixture.operation_id,state:'intent'}]} : original(args))
  const {wrapper,vm} = await open()
  await vm.payWithLightning()
  expect(vi.mocked(rpcClient.call).mock.calls.some(([v])=>v.method==='content.cancel-purchase')).toBe(false)
  expect(nativePay).not.toHaveBeenCalled()
  wrapper.unmount()
})

it('offers Cashu after an unpaid external Lightning QR without checking or canceling its invoice', async () => {
  const saved = { operation_id:'11111111-1111-4111-8111-111111111111', bolt11:'ln-original', payment_hash:hash, price_sats:5, origin:'external', external_exposure:true, state:'pending' }
  localStorage.setItem(receiptKey, JSON.stringify(saved))
  const { wrapper, vm } = await open()
  expect(wrapper.findAll('button').some(button => button.text().includes('Pay from this node’s ecash wallet'))).toBe(true)
  await vm.prepareEcashPay()
  expect(vm.cashuQuote?.operation_id).toBe(cashuQuoteFixture.operation_id)
  expect(localStorage.getItem(receiptKey)).toBe(JSON.stringify(saved))
  const calls = vi.mocked(rpcClient.call).mock.calls.map(([call]) => call.method)
  expect(calls).toContain('content.purchase')
  expect(calls.some(method => ['content.invoice-recover', 'content.invoice-cancel', 'content.cancel-purchase', 'content.payment-status', 'content.invoice-pay', 'content.onchain-recover'].includes(method))).toBe(false)
  expect(nativePay).not.toHaveBeenCalled()
  wrapper.unmount()
})

it('authorizes only the reviewed Cashu operation after an external receive request', async () => {
  localStorage.setItem(receiptKey, JSON.stringify({ operation_id:'11111111-1111-4111-8111-111111111111', bolt11:'ln-original', payment_hash:hash, price_sats:5, origin:'external', external_exposure:true, state:'pending' }))
  const { wrapper, vm } = await open()
  await vm.prepareEcashPay()
  expect(vi.mocked(rpcClient.call).mock.calls.filter(([call]) => call.method === 'content.purchase')).toHaveLength(1)
  await vm.confirmEcashPay()
  const purchases = vi.mocked(rpcClient.call).mock.calls.map(([call]) => call).filter(call => call.method === 'content.purchase')
  expect(purchases).toHaveLength(2)
  expect(purchases[0]?.params).not.toHaveProperty('consent')
  expect(purchases[1]?.params).toMatchObject({ consent: {
    operation_id: cashuQuoteFixture.operation_id,
    envelope_sha256: cashuQuoteFixture.envelope_sha256,
    wallet_debit_sats: cashuQuoteFixture.wallet_debit_sats,
  } })
  expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => ['content.invoice-pay', 'content.onchain-pay', 'content.invoice-recover'].includes(call.method))).toBe(false)
  expect(nativePay).not.toHaveBeenCalled()
  wrapper.unmount()
})

it('offers Cashu after an unpaid external on-chain address while blocking a node funding plan', async () => {
  const { wrapper, vm } = await open()
  vm.onchainAttempt = { ...onchainFixture, phase:'quoted', external_exposure:true, address:'bc1qexampleaddress' }
  await vm.prepareEcashPay()
  expect(vm.cashuQuote?.operation_id).toBe(cashuQuoteFixture.operation_id)
  expect(vm.onchainAttempt.operation_id).toBe(onchainFixture.operation_id)
  expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => ['content.onchain-recover', 'content.onchain-cancel', 'content.cancel-purchase', 'content.payment-status'].includes(call.method))).toBe(false)
  vm.cashuQuote = null
  vm.onchainAttempt = { ...onchainFixture, phase:'plan_prepared', plan_sha256:hash }
  const before = vi.mocked(rpcClient.call).mock.calls.filter(([call]) => call.method === 'content.purchase').length
  await vm.prepareEcashPay()
  expect(vi.mocked(rpcClient.call).mock.calls.filter(([call]) => call.method === 'content.purchase')).toHaveLength(before)
  wrapper.unmount()
})

it('keeps a native Lightning send blocking Cashu', async () => {
  localStorage.setItem(receiptKey, JSON.stringify({ operation_id:'11111111-1111-4111-8111-111111111111', payment_hash:hash, price_sats:5, origin:'native', external_exposure:false, state:'pending' }))
  const { wrapper, vm } = await open()
  expect(wrapper.findAll('button').some(button => button.text().includes('Pay from this node’s ecash wallet'))).toBe(false)
  await vm.prepareEcashPay()
  expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => call.method === 'content.purchase')).toBe(false)
  wrapper.unmount()
})

it('keeps an external invoice without a durable operation ID blocking Cashu', async () => {
  localStorage.setItem(receiptKey, JSON.stringify({ bolt11:'legacy-external', payment_hash:hash, price_sats:5, origin:'external', external_exposure:true, state:'pending' }))
  const { wrapper, vm } = await open()
  await vm.prepareEcashPay()
  expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => call.method === 'content.purchase')).toBe(false)
  wrapper.unmount()
})


it.each(['unspent', 'locally-dispatched'])('shows an external request after Back while retaining the original Cashu attempt: %s', async outcome => {
  const original = vi.mocked(rpcClient.call).getMockImplementation()!
  let quoted = false
  vi.mocked(rpcClient.call).mockImplementation(async args => {
    if (args.method === 'content.payment-status') return {attempts: quoted ? [{operation_id:cashuQuoteFixture.operation_id,state:'intent'}] : []}
    if (args.method === 'content.purchase') { quoted = true; return cashuQuoteFixture }
    return original(args)
  })
  const {wrapper,vm} = await open()
  expect(vm.unspentCashuIntent).toBeNull()
  await wrapper.findAll('button').find(button => button.text().includes('Pay from this node’s ecash wallet'))!.trigger('click')
  await flushPromises()
  expect(vm.cashuQuote.operation_id).toBe(cashuQuoteFixture.operation_id)
  expect(vm.unspentCashuIntent).toBeNull()
  if (outcome === 'locally-dispatched') {
    const key = 'peer-file-cashu:peer.onion:paid-file'
    localStorage.setItem(key, JSON.stringify({...JSON.parse(localStorage.getItem(key)!), dispatched:true}))
  }
  await wrapper.findAll('button').find(button => button.text() === 'Back')!.trigger('click')
  await wrapper.findAll('button').find(button => button.text().includes('Pay from another wallet'))!.trigger('click')
  await vi.waitFor(()=>expect(vm.invoiceWaiting).toBe(false))
  const calls = vi.mocked(rpcClient.call).mock.calls.map(([args]) => args)
  expect(calls.filter(args => args.method === 'content.purchase')).toHaveLength(1)
  expect(calls.filter(args => args.method === 'content.purchase')[0]?.params).not.toHaveProperty('consent')
  expect(nativePay).not.toHaveBeenCalled()
  expect(calls.filter(args => args.method === 'content.invoice-create')).toHaveLength(1)
  expect(calls.some(args => ['content.cancel-purchase','content.invoice-pay','lnd.sendcoins'].includes(args.method))).toBe(false)
  expect(vm.cashuRecoveryRequired).toBe(true)
  expect(localStorage.getItem('peer-file-cashu:peer.onion:paid-file')).not.toBeNull()
  wrapper.unmount()
})

it.each([false, true])('dismisses payment choices locally without checking or cancelling an original invoice: retained=%s', async retained => {
  const id = '11111111-1111-4111-8111-111111111111'
  vi.mocked(rpcClient.call).mockImplementation(async ({ method }) => {
    if (method === 'content.invoice-attempt' && retained) return { attempt: { operation_id: id, price_sats: 5, external_exposure: true, status: null } }
    return { items: [], attempts: [], attempt: null }
  })
  const { wrapper, vm } = await open()
  const before = vi.mocked(rpcClient.call).mock.calls.length
  await wrapper.get('.payment-dismiss').trigger('click')
  expect(vm.payItem).toBeNull()
  expect(vi.mocked(rpcClient.call).mock.calls).toHaveLength(before)
  vm.openPayModal(item)
  await flushPromises()
  expect(vm.invoiceOperationId).toBeNull()
  expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => ['content.invoice-attempt', 'content.payment-status', 'content.onchain-attempt'].includes(call.method))).toBe(false)
  expect(vi.mocked(rpcClient.call).mock.calls.some(([call]) => ['content.invoice-cancel', 'content.cancel-purchase', 'content.invoice-create', 'content.invoice-pay', 'content.purchase'].includes(call.method))).toBe(false)
  wrapper.unmount()
})

it('reuses the existing preview with paid-image protection and falls back to the folder file icon', async () => {
  const { wrapper, vm } = await open()
  expect(wrapper.get('.payment-file-preview path').attributes('d')).toBe(vm.fileIconPath(item.mime_type))
  expect(wrapper.get('.payment-file-name').text()).toBe(item.filename)
  vm.payItem = { ...item, filename: 'folder/photo.png', mime_type: 'image/png' }
  vm.previewUrls[item.id] = 'blob:existing-preview'
  const before = vi.mocked(rpcClient.call).mock.calls.length
  await flushPromises()
  expect(wrapper.get('.payment-file-preview img').attributes('src')).toBe('blob:existing-preview')
  expect(wrapper.get('.payment-file-preview img').attributes('style')).toContain('blur(16px)')
  expect(wrapper.get('.payment-file-name').text()).toBe('photo.png')
  expect(vi.mocked(rpcClient.call).mock.calls).toHaveLength(before)
  wrapper.unmount()
})
