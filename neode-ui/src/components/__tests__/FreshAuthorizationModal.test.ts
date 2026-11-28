import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createMemoryHistory, createRouter } from 'vue-router'
import { rpcClient } from '@/api/rpc-client'
import { fetchPackageCredentials } from '@/api/packageCredentials'
import FreshAuthorizationModal from '../FreshAuthorizationModal.vue'
import { cancelFreshAuthorization, freshAuthorizationState, protectedOperationLabels } from '@/services/freshAuthorization'

const mockFetch = vi.fn()
let wrapper: VueWrapper
let router: ReturnType<typeof createRouter>
const refused = () => response({ error: { code: -32041, message: 'Requires fresh password and 2FA authorization for this operation' } })
const granted = () => response({ result: { reauth_token: 'fixture-one-use-grant', expires_in_secs: 60 } })
function response(body: unknown, status = 200): Response {
  return { ok: status === 200, status, statusText: 'Fixture response', json: async () => body } as Response
}
function requests() {
  return mockFetch.mock.calls.map((call) => JSON.parse(call[1].body as string))
}
async function submit(password = 'fixture-password', code = '') {
  await wrapper.get('#fresh-authorization-password').setValue(password)
  await wrapper.get('#fresh-authorization-code').setValue(code)
  await wrapper.get('form').trigger('submit')
  await flushPromises()
}

beforeEach(async () => {
  vi.stubGlobal('fetch', mockFetch)
  mockFetch.mockReset()
  vi.spyOn(window.history, 'back').mockImplementation(() => {})
  router = createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/wallet', component: { template: '<div />' } }, { path: '/settings', component: { template: '<div />' } }],
  })
  await router.push('/wallet')
  await router.isReady()
  wrapper = mount(FreshAuthorizationModal, {
    attachTo: document.body,
    global: { plugins: [router], stubs: { teleport: true } },
  })
})
afterEach(async () => {
  cancelFreshAuthorization()
  await flushPromises()
  wrapper.unmount()
  document.body.innerHTML = ''
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('fresh authorization with the real RPC client', () => {
  it.each(Object.keys(protectedOperationLabels))('does not submit %s with a grant after failed proof and cancellation', async method => {
    mockFetch.mockResolvedValueOnce(refused()).mockResolvedValueOnce(response({ error: { code: -1, message: 'Invalid proof' } }))
    const result = expect(rpcClient.call({ method, params: {} })).rejects.toThrow('Authorization cancelled')
    await flushPromises()
    await submit('wrong-password', '000000')
    expect(wrapper.get('[role="alert"]').text()).toBe('Invalid proof')
    await wrapper.get('[aria-label="Close"]').trigger('click')
    await result
    expect(requests().map(r => r.method)).toEqual([method, 'auth.reauthenticate'])
    expect(freshAuthorizationState.value).toBeNull()
  })
  it('mints the short-lived app capability only after password proof, then redeems it once', async () => {
    mockFetch.mockResolvedValueOnce(refused()).mockResolvedValueOnce(granted())
      .mockResolvedValueOnce(response({ result: { capability: 'fixture-capability', expires_in_ms: 30000 } }))
      .mockResolvedValueOnce(response({ result: { credentials: [{ label: 'Password', value: 'fixture-secret' }] } }))
    const result = fetchPackageCredentials('photoprism')
    await flushPromises()
    expect(requests()).toEqual([{ method: 'package.credentials-authorize', params: { app_id: 'photoprism' } }])
    expect(wrapper.text()).toContain('photoprism')
    await submit()
    await expect(result).resolves.toEqual({ credentials: [{ label: 'Password', value: 'fixture-secret' }] })
    expect(requests()).toEqual([
      { method: 'package.credentials-authorize', params: { app_id: 'photoprism' } },
      { method: 'auth.reauthenticate', params: { method: 'package.credentials-authorize', params: { app_id: 'photoprism' }, password: 'fixture-password', code: '' } },
      { method: 'package.credentials-authorize', params: { app_id: 'photoprism', reauth_token: 'fixture-one-use-grant' } },
      { method: 'package.credentials', params: { app_id: 'photoprism', capability: 'fixture-capability' } },
    ])
  })

  it.each([
    ['lnd.sendcoins', { amount: 123, addr: 'fixture-address' }],
    ['identity.sign', { id: 'fixture-identity', message: 'private-message' }],
    ['auth.createDeviceToken', { name: 'Fixture tablet' }],
    ['package.credentials-authorize', { app_id: 'photoprism' }],
    ['auth.session-policy.set', { reauth_for_funds: false }],
  ])('authorizes exactly the requested %s operation', async (method, params) => {
    const persist = vi.spyOn(Storage.prototype, 'setItem')
    mockFetch.mockResolvedValueOnce(refused()).mockResolvedValueOnce(granted())
      .mockResolvedValueOnce(response({ result: { success: true } }))
    const result = rpcClient.call({ method, params })
    await flushPromises()
    expect(requests()).toEqual([{ method, params }])
    expect(wrapper.get('[role="dialog"]').text()).toContain('Confirm with your password')
    expect(wrapper.text()).not.toContain('private-message')
    expect(wrapper.text()).not.toContain('fixture-capability')
    await submit('fixture-password', '123456')
    await expect(result).resolves.toEqual({ success: true })
    expect(requests()).toEqual([
      { method, params },
      { method: 'auth.reauthenticate', params: { method, params, password: 'fixture-password', code: '123456' } },
      { method, params: { ...params, reauth_token: 'fixture-one-use-grant' } },
    ])
    expect(wrapper.find('[role="dialog"]').exists()).toBe(false)
    expect(freshAuthorizationState.value).toBeNull()
    expect(persist).not.toHaveBeenCalled()
  })

  it('freezes nested parameters before the first request and keeps later edits out of proof and dispatch', async () => {
    mockFetch.mockResolvedValueOnce(refused()).mockResolvedValueOnce(granted())
      .mockResolvedValueOnce(response({ result: 'signed' }))
    const params = { id: 'identity-a', event: { content: 'original', tags: [['p', 'destination-a']] } }
    const result = rpcClient.call({ method: 'identity.nostr-sign', params })
    params.event.content = 'edited'
    params.event.tags[0]![1] = 'destination-b'
    params.id = 'identity-b'
    await flushPromises()
    expect(wrapper.text()).toContain('identity-a')
    expect(wrapper.text()).not.toContain('identity-b')
    await submit()
    await expect(result).resolves.toBe('signed')
    const original = { id: 'identity-a', event: { content: 'original', tags: [['p', 'destination-a']] } }
    expect(requests()[1].params.params).toEqual(original)
    expect(requests()[2].params).toEqual({ ...original, reauth_token: 'fixture-one-use-grant' })
  })

  it('shows proof errors without dispatch and requires another explicit submission', async () => {
    mockFetch.mockResolvedValueOnce(refused())
      .mockResolvedValueOnce(response({ error: { code: -1, message: 'Incorrect password or code' } }))
      .mockResolvedValueOnce(granted()).mockResolvedValueOnce(response({ result: 'paid' }))
    const result = rpcClient.call({ method: 'lnd.payinvoice', params: { invoice: 'fixture-invoice' } })
    await flushPromises()
    await submit('wrong', '111111')
    expect(wrapper.get('[role="alert"]').text()).toBe('Incorrect password or code')
    expect((wrapper.get('#fresh-authorization-password').element as HTMLInputElement).value).toBe('')
    expect((wrapper.get('#fresh-authorization-code').element as HTMLInputElement).value).toBe('')
    expect(requests().map(r => r.method)).toEqual(['lnd.payinvoice', 'auth.reauthenticate'])
    await submit('correct', '222222')
    await expect(result).resolves.toBe('paid')
    expect(requests().map(r => r.method)).toEqual(['lnd.payinvoice', 'auth.reauthenticate', 'auth.reauthenticate', 'lnd.payinvoice'])
  })

  it.each(['close', 'route', 'abort', 'unmount'] as const)('cancels on %s before any proof or payment', async (action) => {
    mockFetch.mockResolvedValueOnce(refused())
    const controller = new AbortController()
    const result = expect(rpcClient.call({ method: 'lnd.sendcoins', signal: controller.signal })).rejects.toThrow('Authorization cancelled')
    await flushPromises()
    await wrapper.get('#fresh-authorization-password').setValue('do-not-retain')
    if (action === 'close') await wrapper.get('[aria-label="Close"]').trigger('click')
    if (action === 'route') await router.push('/settings')
    if (action === 'abort') controller.abort()
    if (action === 'unmount') wrapper.unmount()
    await result
    await flushPromises()
    expect(mockFetch).toHaveBeenCalledOnce()
    expect(freshAuthorizationState.value).toBeNull()
  })

  it('does not dispatch a late grant after cancellation during proof', async () => {
    let finishProof!: (response: Response) => void
    mockFetch.mockResolvedValueOnce(refused())
      .mockImplementationOnce(() => new Promise<Response>(resolve => { finishProof = resolve }))
    const result = expect(rpcClient.call({ method: 'lnd.sendcoins' })).rejects.toThrow('Authorization cancelled')
    await flushPromises()
    await submit()
    expect(wrapper.text()).toContain('Checking…')
    expect((wrapper.get('#fresh-authorization-password').element as HTMLInputElement).value).toBe('')
    await wrapper.get('[aria-label="Close"]').trigger('click')
    finishProof(granted())
    await result
    await flushPromises()
    expect(requests().map(r => r.method)).toEqual(['lnd.sendcoins', 'auth.reauthenticate'])
    expect(mockFetch.mock.calls[1]![1].signal.aborted).toBe(true)
  })

  it('refuses overlapping authorization without changing the first operation', async () => {
    mockFetch.mockResolvedValueOnce(refused()).mockResolvedValueOnce(refused())
      .mockResolvedValueOnce(granted()).mockResolvedValueOnce(response({ result: 'first-paid' }))
    const first = rpcClient.call({ method: 'lnd.sendcoins', params: { amount: 1 } })
    await flushPromises()
    await expect(rpcClient.call({ method: 'lnd.sendcoins', params: { amount: 2 } })).rejects.toThrow('current authorization')
    expect(wrapper.text()).toContain('1')
    await submit()
    await expect(first).resolves.toBe('first-paid')
    expect(requests()[2].params.params).toEqual({ amount: 1 })
    expect(requests()[3].params.amount).toBe(1)
  })

  it('never treats a downstream lookalike error as authorization permission', async () => {
    mockFetch.mockResolvedValueOnce(response({ error: { code: -1, message: 'Requires fresh password and 2FA authorization for this operation' } }))
    await expect(rpcClient.call({ method: 'lnd.sendcoins' })).rejects.toThrow('Requires fresh')
    expect(mockFetch).toHaveBeenCalledOnce()
    expect(freshAuthorizationState.value).toBeNull()
  })

  it.each(['network', 'gateway', 'grant-refusal'])('does not replay authorized operation after %s failure', async (failure) => {
    mockFetch.mockResolvedValueOnce(refused()).mockResolvedValueOnce(granted())
    if (failure === 'network') mockFetch.mockRejectedValueOnce(new TypeError('Failed to fetch'))
    if (failure === 'gateway') mockFetch.mockResolvedValueOnce(response({}, 502))
    if (failure === 'grant-refusal') mockFetch.mockResolvedValueOnce(refused())
    const result = expect(rpcClient.call({ method: 'lnd.sendcoins', maxRetries: 10 })).rejects.toThrow()
    await flushPromises()
    await submit()
    await result
    expect(mockFetch).toHaveBeenCalledTimes(3)
    expect(freshAuthorizationState.value).toBeNull()
  })

  it('does not retry a funds operation on an ambiguous initial transport failure', async () => {
    mockFetch.mockRejectedValueOnce(new TypeError('Failed to fetch'))
    await expect(rpcClient.call({ method: 'lnd.sendcoins', maxRetries: 10 })).rejects.toThrow('Failed to fetch')
    expect(mockFetch).toHaveBeenCalledOnce()
    expect(freshAuthorizationState.value).toBeNull()
  })

  it('never replaces an explicitly supplied rejected grant with another authorization', async () => {
    mockFetch.mockResolvedValueOnce(refused())
    await expect(rpcClient.call({ method: 'lnd.sendcoins', params: { reauth_token: 'expired' } })).rejects.toThrow('Requires fresh')
    expect(mockFetch).toHaveBeenCalledOnce()
    expect(freshAuthorizationState.value).toBeNull()
  })

  it('rejects malformed proof without dispatching or storing it', async () => {
    mockFetch.mockResolvedValueOnce(refused()).mockResolvedValueOnce(response({ result: { reauth_token: '' } }))
    const result = expect(rpcClient.call({ method: 'lnd.sendcoins' })).rejects.toThrow('Authorization cancelled')
    await flushPromises()
    await submit()
    expect(wrapper.get('[role="alert"]').text()).toBe('Authorization response was invalid')
    expect(mockFetch).toHaveBeenCalledTimes(2)
    cancelFreshAuthorization()
    await result
  })

  it('cancels the pending operation when logging out', async () => {
    mockFetch.mockResolvedValueOnce(refused()).mockResolvedValueOnce(response({ result: null }))
    const result = expect(rpcClient.call({ method: 'lnd.sendcoins' })).rejects.toThrow('Authorization cancelled')
    await flushPromises()
    await rpcClient.call({ method: 'auth.logout' })
    await result
    expect(requests().map(r => r.method)).toEqual(['lnd.sendcoins', 'auth.logout'])
    expect(freshAuthorizationState.value).toBeNull()
  })

  it('fails closed when the shared dialog is unavailable', async () => {
    wrapper.unmount()
    mockFetch.mockResolvedValueOnce(refused())
    await expect(rpcClient.call({ method: 'lnd.sendcoins' })).rejects.toThrow('Open the dashboard')
    expect(mockFetch).toHaveBeenCalledOnce()
  })

  it('keeps paid-file recovery free of authorization or an extra payment', async () => {
    mockFetch.mockResolvedValueOnce(response({ result: { recovered: true } }))
    await expect(rpcClient.call({ method: 'content.invoice-recover', params: { operation_id: 'already-paid' } })).resolves.toEqual({ recovered: true })
    expect(requests()).toEqual([{ method: 'content.invoice-recover', params: { operation_id: 'already-paid' } }])
    expect(freshAuthorizationState.value).toBeNull()
  })
})
