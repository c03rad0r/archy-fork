import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { watch } from 'vue'
import { createRouter, createMemoryHistory } from 'vue-router'
import { rpcClient } from '@/api/rpc-client'
import FreshAuthorizationModal from '../FreshAuthorizationModal.vue'
import { cancelFreshAuthorization, createFreshAuthorizationScope, freshAuthorizationState, requestFreshAuthorization, submitFreshAuthorization } from '@/services/freshAuthorization'

const fetcher = vi.fn()
const wrappers: VueWrapper[] = []
const response = (body: unknown) => ({ ok: true, status: 200, json: async () => body }) as Response
const refused = () => response({ error: { code: -32041, message: 'Fresh authorization required' } })
const grant = () => response({ result: { reauth_token: 'exact-once' } })
const requests = () => fetcher.mock.calls.map((call) => JSON.parse(call[1].body))
let router: ReturnType<typeof createRouter>
async function host(scope?: symbol) {
  const parent = document.createElement('section'); parent.style.position = 'relative'; document.body.append(parent)
  const wrapper = mount(FreshAuthorizationModal, { props: { scope }, attachTo: parent, global: { plugins: [router] } })
  wrappers.push(wrapper); return { wrapper, parent }
}
async function submit(wrapper: VueWrapper) {
  await wrapper.get('#fresh-authorization-password').setValue('private-password')
  await wrapper.get('form').trigger('submit'); await flushPromises()
}
beforeEach(async () => {
  vi.stubGlobal('fetch', fetcher); fetcher.mockReset()
  vi.spyOn(window.history, 'back').mockImplementation(() => {})
  router = createRouter({ history: createMemoryHistory(), routes: [{ path: '/', component: { template: '<div />' } }] })
  await router.push('/'); await router.isReady()
})
afterEach(async () => {
  cancelFreshAuthorization(); await flushPromises()
  wrappers.splice(0).forEach(wrapper => wrapper.unmount())
  document.body.innerHTML = ''; vi.restoreAllMocks(); vi.unstubAllGlobals()
})
describe('app-owned payment authorization', () => {
  it('contains only the originating app prompt and keeps exact wire parameters', async () => {
    const global = await host(), scope = createFreshAuthorizationScope(), scoped = await host(scope), other = await host(createFreshAuthorizationScope())
    fetcher.mockResolvedValueOnce(refused()).mockResolvedValueOnce(grant()).mockResolvedValueOnce(response({ result: { paid: true } }))
    const params = { consent: { operation_id: 'original', envelope_sha256: 'bound', wallet_debit_sats: 2 } }
    const operation = rpcClient.call({ method: 'content.native-rental-checkout', params, authorizationScope: scope })
    await flushPromises()
    expect(scoped.parent.querySelector('[role="dialog"]')).not.toBeNull()
    expect(scoped.wrapper.find('.absolute.inset-0').exists()).toBe(true)
    expect(scoped.wrapper.find('.fixed').exists()).toBe(false)
    expect(global.parent.querySelector('[role="dialog"]')).toBeNull()
    expect(other.parent.querySelector('[role="dialog"]')).toBeNull()
    await submit(scoped.wrapper); await expect(operation).resolves.toEqual({ paid: true })
    expect(requests()).toEqual([
      { method: 'content.native-rental-checkout', params },
      { method: 'auth.reauthenticate', params: { method: 'content.native-rental-checkout', params, password: 'private-password', code: '' } },
      { method: 'content.native-rental-checkout', params: { ...params, reauth_token: 'exact-once' } },
    ])
  })
  it('keeps legacy embedded Lightning payment authorization in its app scope', async () => {
    await host(); const scope = createFreshAuthorizationScope(), scoped = await host(scope)
    fetcher.mockResolvedValueOnce(refused()).mockResolvedValueOnce(grant()).mockResolvedValueOnce(response({ result: { status: 'succeeded', payment_hash: 'a'.repeat(64), amount_sats: 2 } }))
    const result = rpcClient.payLightningInvoice({ payment_request: 'original-invoice' }, undefined, { authorizationScope: scope })
    await flushPromises(); expect(scoped.parent.querySelector('[role="dialog"]')).not.toBeNull()
    await submit(scoped.wrapper); expect((await result).status).toBe('succeeded')
    expect(requests()[2]).toEqual({ method: 'lnd.payinvoice', params: { payment_request: 'original-invoice', reauth_token: 'exact-once' } })
  })
  it('never falls back to the global prompt when the owning app is absent', async () => {
    await host(); fetcher.mockResolvedValueOnce(refused())
    const operation = rpcClient.call({ method: 'content.native-rental-checkout', authorizationScope: createFreshAuthorizationScope() })
    await expect(operation).rejects.toThrow('Open the dashboard')
    expect(freshAuthorizationState.value).toBeNull(); expect(requests()).toHaveLength(1)
  })
  it('ordinary concurrent authorization cannot steal a scoped request', async () => {
    await host(); const scope = createFreshAuthorizationScope(), scoped = await host(scope)
    fetcher.mockResolvedValue(refused())
    const first = rpcClient.call({ method: 'content.native-rental-checkout', authorizationScope: scope }).catch(error => error)
    await flushPromises()
    await expect(rpcClient.call({ method: 'lnd.sendcoins' })).rejects.toThrow('Finish or cancel')
    expect(freshAuthorizationState.value?.scope).toBe(scope)
    await scoped.wrapper.get('[aria-label="Close"]').trigger('click')
    expect(await first).toBeInstanceOf(Error); expect(requests()).toHaveLength(2)
  })
  it('unmount during password proof aborts it and never dispatches the payment', async () => {
    const scope = createFreshAuthorizationScope(), scoped = await host(scope)
    let finish!: (response: Response) => void
    fetcher.mockResolvedValueOnce(refused()).mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
    const operation = rpcClient.call({ method: 'content.native-rental-checkout', authorizationScope: scope }).catch(error => error)
    await flushPromises(); await submit(scoped.wrapper)
    scoped.wrapper.unmount(); finish(grant()); await flushPromises()
    expect(await operation).toBeInstanceOf(Error)
    expect(fetcher.mock.calls[1]![1].signal.aborted).toBe(true); expect(requests()).toHaveLength(2)
  })
  it('closing the owner after proof but before token dispatch prevents payment', async () => {
    const scope = createFreshAuthorizationScope(), scoped = await host(scope)
    fetcher.mockResolvedValueOnce(refused()).mockResolvedValueOnce(grant())
    const operation = rpcClient.call({ method: 'content.native-rental-checkout', authorizationScope: scope }).catch(error => error)
    await flushPromises()
    const stop = watch(freshAuthorizationState, (state, previous) => { if (!state && previous?.scope === scope) scoped.wrapper.unmount() }, { flush: 'sync' })
    await submit(scoped.wrapper); stop()
    expect(await operation).toBeInstanceOf(Error); expect(requests()).toHaveLength(2)
  })
  it('never reuses an earlier password or submit identity for a replacement request', async () => {
    const scope = createFreshAuthorizationScope(), scoped = await host(scope)
    const authorize = vi.fn(async () => 'proof')
    const first = requestFreshAuthorization({ method: 'lnd.sendcoins', params: { amount: 2 }, scope, authorize }).catch(error => error)
    await flushPromises(); await scoped.wrapper.get('#fresh-authorization-password').setValue('old-password')
    const oldId = freshAuthorizationState.value!.requestId
    cancelFreshAuthorization()
    const second = requestFreshAuthorization({ method: 'lnd.sendcoins', params: { amount: 3 }, scope, authorize }).catch(error => error)
    await submitFreshAuthorization('old-password', '', oldId, scope)
    await scoped.wrapper.get('form').trigger('submit'); await flushPromises()
    expect(authorize).not.toHaveBeenCalled()
    expect((scoped.wrapper.get('#fresh-authorization-password').element as HTMLInputElement).value).toBe('')
    cancelFreshAuthorization(); await first; await second
  })
  it('a remounted scope cannot receive the earlier scope lease token', async () => {
    const scope = createFreshAuthorizationScope(), scoped = await host(scope)
    fetcher.mockResolvedValueOnce(refused()).mockResolvedValueOnce(grant())
    const operation = rpcClient.call({ method: 'content.native-rental-checkout', authorizationScope: scope }).catch(error => error)
    await flushPromises()
    const stop = watch(freshAuthorizationState, (state, previous) => {
      if (!state && previous?.scope === scope) { scoped.wrapper.unmount(); void host(scope) }
    }, { flush: 'sync' })
    await submit(scoped.wrapper); stop()
    expect(await operation).toBeInstanceOf(Error); expect(requests()).toHaveLength(2)
  })
  it('keeps the ordinary dashboard prompt global and does not prompt successful reads', async () => {
    await host(); const scoped = await host(createFreshAuthorizationScope())
    fetcher.mockResolvedValueOnce(response({ result: { state: 'confirmation_required' } })).mockResolvedValueOnce(refused())
    await rpcClient.call({ method: 'content.native-rental-checkout', params: { max_wallet_debit: 0 } })
    expect(freshAuthorizationState.value).toBeNull()
    const payment = rpcClient.call({ method: 'lnd.sendcoins' }).catch(error => error)
    await flushPromises()
    expect(document.body.querySelector('.safe-modal-overlay.fixed [role="dialog"]')).not.toBeNull()
    expect(scoped.parent.querySelector('[role="dialog"]')).toBeNull()
    cancelFreshAuthorization(); await payment
  })
})
