import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import Web5Identities from '../Web5Identities.vue'
import { rpcClient } from '@/api/rpc-client'
import { signerLoginAllowedHere } from '@/api/signer-login'
import type { ManagedIdentity } from '../types'

vi.mock('vue-i18n', () => ({
  useI18n: () => ({ t: (key: string) => key }),
}))

vi.mock('@/api/rpc-client', () => ({
  rpcClient: {
    call: vi.fn(),
  },
}))

vi.mock('@/api/signer-login', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/api/signer-login')>()),
  signerLoginAllowedHere: vi.fn(() => true),
}))

vi.mock('../utils', () => ({
  safeClipboardWrite: vi.fn(),
}))

function makeIdentity(name: string): ManagedIdentity {
  return {
    id: name,
    name,
    purpose: 'personal',
    pubkey: `${name}-pubkey`,
    did: `did:key:${name}`,
    created_at: '2026-06-10T10:00:00Z',
    is_default: true,
    profile: {},
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe('Web5Identities', () => {
  it('opens private keys through the shared authorization modal without a second password field', async () => {
    const identity = makeIdentity('Personal')
    vi.mocked(rpcClient.call).mockResolvedValue({ ed25519_secret_hex: 'secret', nostr_secret_hex: null, nostr_nsec: null })
    const wrapper = mount(Web5Identities, {
      props: { showStagger: false },
      global: { stubs: { Teleport: true } },
    })
    const vm = wrapper.vm as unknown as { openKeyViewer: (identity: ManagedIdentity) => void }
    vm.openKeyViewer(identity)
    await wrapper.vm.$nextTick()

    const unlock = wrapper.findAll('button').find(button => button.text() === 'Unlock')
    expect(unlock).toBeDefined()
    expect(unlock!.classes()).toContain('w-full')
    expect(wrapper.find('input[type="password"]').exists()).toBe(false)
    await unlock!.trigger('click')
    await flushPromises()

    expect(rpcClient.call).toHaveBeenCalledWith({ method: 'identity.export-keys', params: { id: identity.id }, signal: expect.any(AbortSignal) })
    expect(wrapper.text()).toContain('secret')
  })

  it('discards a late key export after switching identities', async () => {
    const pending = deferred<{ ed25519_secret_hex: string }>()
    vi.mocked(rpcClient.call).mockReturnValueOnce(pending.promise)
    const wrapper = mount(Web5Identities, { props: { showStagger: false }, global: { stubs: { Teleport: true } } })
    const vm = wrapper.vm as unknown as { openKeyViewer(i: ManagedIdentity): void; unlockPrivateKeys(): Promise<void> }
    vm.openKeyViewer(makeIdentity('First'))
    const unlock = vm.unlockPrivateKeys()
    vm.openKeyViewer(makeIdentity('Second'))
    pending.resolve({ ed25519_secret_hex: 'fixture-private-key' })
    await unlock
    await flushPromises()
    expect(wrapper.text()).not.toContain('fixture-private-key')
    wrapper.unmount()
  })

  it('keeps identities visible while refresh is pending or fails', async () => {
    vi.mocked(rpcClient.call).mockResolvedValueOnce({
      identities: [makeIdentity('Personal')],
    })

    const wrapper = mount(Web5Identities, {
      props: { showStagger: false },
    })

    await (wrapper.vm as unknown as { loadIdentities: () => Promise<void> }).loadIdentities()
    await flushPromises()

    expect(wrapper.text()).toContain('Personal')

    const pending = deferred<{ identities: ManagedIdentity[] }>()
    vi.mocked(rpcClient.call).mockReturnValueOnce(pending.promise)

    const refresh = (wrapper.vm as unknown as { loadIdentities: () => Promise<void> }).loadIdentities()
    await wrapper.vm.$nextTick()

    expect(wrapper.text()).toContain('Personal')
    expect(wrapper.text()).toContain('Refreshing identities...')
    expect(wrapper.text()).not.toContain('common.loading')

    pending.reject(new Error('offline'))
    await refresh
    await flushPromises()

    expect(wrapper.text()).toContain('Personal')
    expect(wrapper.text()).not.toContain('Refreshing identities...')
  })

  it('turns a saved profile into the identity success screen with honest relay coverage', async () => {
    const identity = makeIdentity('Personal')
    vi.mocked(rpcClient.call).mockImplementation((request: { method: string }) => {
      if (request.method === 'identity.update-profile') return Promise.resolve({})
      if (request.method === 'identity.list') return Promise.resolve({ identities: [identity] })
      if (request.method === 'identity.publish-profile') {
        return Promise.resolve({
          event_id: 'event-123', accepted: ['wss://one'],
          rejected: [['wss://two', 'write denied']], relays_attempted: 2, published: true,
        })
      }
      return Promise.resolve({})
    })
    const wrapper = mount(Web5Identities, {
      props: { showStagger: false },
      global: { stubs: { Teleport: true } },
    })
    const vm = wrapper.vm as unknown as {
      openProfileEditor: (identity: ManagedIdentity) => void
      publishProfile: () => Promise<void>
    }
    vm.openProfileEditor(identity)
    await wrapper.vm.$nextTick()
    await vm.publishProfile()
    await flushPromises()

    expect(wrapper.text()).toContain('IDENTITY UPDATED')
    expect(wrapper.text()).toContain('Published to 1/2 configured relays.')
    expect(wrapper.text()).toContain('wss://two rejected the event: write denied')
    expect(wrapper.text()).toContain('event-123')
  })

  it('badges linked identities and offers to link a signer', async () => {
    const linked = { ...makeIdentity('Hardware key'), origin: 'linked' as const }
    const local = { ...makeIdentity('Personal'), is_default: false }
    vi.mocked(rpcClient.call).mockResolvedValue({ identities: [linked, local] })
    const wrapper = mount(Web5Identities, {
      props: { showStagger: false },
      global: { stubs: { Teleport: true } },
    })
    await (wrapper.vm as unknown as { loadIdentities: () => Promise<void> }).loadIdentities()
    await flushPromises()

    // One badge per layout (phone card + wide row) for the linked identity only.
    expect(wrapper.findAll('[data-testid="linked-badge"]')).toHaveLength(2)
    // useI18n is mocked to echo keys in this file.
    expect(wrapper.find('[data-testid="link-signer-button"]').text()).toBe('signer.link.button')
    expect(wrapper.find('[data-testid="linked-badge"]').text()).toBe('signer.link.badge')
    expect(wrapper.find('[data-testid="link-signer-form"]').exists()).toBe(false)

    await wrapper.find('[data-testid="link-signer-button"]').trigger('click')
    expect(wrapper.find('[data-testid="link-signer-form"]').exists()).toBe(true)
  })

  it('refreshes the list after a signer is linked', async () => {
    vi.mocked(rpcClient.call).mockImplementation((request: { method: string }) => {
      if (request.method === 'identity.link-nip46') return Promise.resolve({ id: 'linked-1', name: 'My signer' })
      return Promise.resolve({ identities: [] })
    })
    const wrapper = mount(Web5Identities, {
      props: { showStagger: false },
      global: { stubs: { Teleport: true } },
    })
    await wrapper.find('[data-testid="link-signer-button"]').trigger('click')
    await wrapper.find('[data-testid="link-signer-mode-paste"]').trigger('click')
    await wrapper.find('#link-signer-uri').setValue('bunker://abc')
    await wrapper.find('#link-signer-name').setValue('My signer')
    await wrapper.find('[data-testid="link-signer-paste-form"]').trigger('submit')
    await flushPromises()

    expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({
      method: 'identity.link-nip46', params: { bunker_uri: 'bunker://abc', name: 'My signer' },
    }))
    expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({ method: 'identity.list' }))
    const toasts = wrapper.emitted('toast') ?? []
    expect(toasts[toasts.length - 1]).toEqual(['signer.link.linked'])
    expect(wrapper.find('[data-testid="link-signer-form"]').exists()).toBe(false)
  })

  describe('offering login after a signer is linked', () => {
    async function linkByPairing(enrolled: number) {
      vi.mocked(rpcClient.call).mockImplementation((request: { method: string }) => {
        switch (request?.method) {
          case 'nostr.list-relays': return Promise.resolve({ relays: [{ url: 'wss://r.example', connected: true, enabled: true, added_at: 'x' }] })
          case 'identity.link-nostrconnect-start': return Promise.resolve({ pairing_id: 'p1', uri: 'nostrconnect://abc' })
          case 'identity.link-nostrconnect-finish': return Promise.resolve({ status: 'linked', identity: { id: 'linked-7', name: 'Phone' } })
          case 'auth.signer.enrol.start': return Promise.resolve({ attempt_id: 'e1', code: '0042' })
          case 'auth.signer.enrol.finish': return new Promise(() => {})
          case 'auth.signer.list': return Promise.resolve(Array.from({ length: enrolled }, (_, i) => ({ identity_id: `s${i}`, pubkey: 'ab', added_at: 'x', name: `S${i}` })))
          default: return Promise.resolve({ identities: [] })
        }
      })
      const wrapper = mount(Web5Identities, { props: { showStagger: false }, global: { stubs: { Teleport: true } } })
      await wrapper.find('[data-testid="link-signer-button"]').trigger('click')
      await wrapper.find('[data-testid="link-signer-scan-form"]').trigger('submit')
      // The real QR encoder runs before the first poll, so wait for the toast.
      await vi.waitFor(() => expect(wrapper.emitted('toast')).toBeTruthy())
      await flushPromises()
      return wrapper
    }

    beforeEach(() => vi.mocked(rpcClient.call).mockClear())

    afterEach(() => {
      vi.mocked(signerLoginAllowedHere).mockReturnValue(true)
    })

    it('shows "Use it to log in too" with room and on the right port, then enrols the new identity', async () => {
      const wrapper = await linkByPairing(2)
      expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({
        method: 'identity.link-nostrconnect-start', params: { name: 'signer.link.defaultName', relays: ['wss://r.example'] },
      }))
      expect(wrapper.find('[data-testid="linked-signer-offer"]').exists()).toBe(true)
      expect(wrapper.find('[data-testid="link-signer-form"]').exists()).toBe(false)
      expect(wrapper.emitted('toast')?.slice(-1)[0]).toEqual(['signer.link.linked'])

      await wrapper.find('[data-testid="use-signer-to-log-in"]').trigger('click')
      await wrapper.find('#offer-signer-password').setValue('hunter2hunter2')
      await wrapper.find('#offer-signer-password').trigger('submit')
      await flushPromises()
      expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({
        method: 'auth.signer.enrol.start', params: { identity_id: 'linked-7', password: 'hunter2hunter2' },
      }))
    })

    it('"Not now" closes the dialog', async () => {
      const wrapper = await linkByPairing(0)
      await wrapper.find('[data-testid="linked-signer-not-now"]').trigger('click')
      expect(wrapper.find('[data-testid="linked-signer-offer"]').exists()).toBe(false)
      expect(wrapper.find('[data-testid="link-signer-form"]').exists()).toBe(false)
    })

    it('does not offer it when five login signers are already enrolled', async () => {
      const wrapper = await linkByPairing(5)
      expect(wrapper.find('[data-testid="linked-signer-offer"]').exists()).toBe(false)
      expect(wrapper.find('[data-testid="link-signer-form"]').exists()).toBe(false)
      expect(wrapper.emitted('toast')?.slice(-1)[0]).toEqual(['signer.link.linked'])
    })

    it('keeps "Show code" away while the offer is being decided', async () => {
      let release!: (v: unknown[]) => void
      const held = new Promise<unknown[]>(r => { release = r })
      vi.mocked(rpcClient.call).mockImplementation((request: { method: string }) => {
        switch (request?.method) {
          case 'nostr.list-relays': return Promise.resolve({ relays: [{ url: 'wss://r.example', connected: true, enabled: true, added_at: 'x' }] })
          case 'identity.link-nostrconnect-start': return Promise.resolve({ pairing_id: 'p1', uri: 'nostrconnect://abc' })
          case 'identity.link-nostrconnect-finish': return Promise.resolve({ status: 'linked', identity: { id: 'linked-7', name: 'Phone' } })
          case 'auth.signer.list': return held
          default: return Promise.resolve({ identities: [] })
        }
      })
      const wrapper = mount(Web5Identities, { props: { showStagger: false }, global: { stubs: { Teleport: true } } })
      await wrapper.find('[data-testid="link-signer-button"]').trigger('click')
      await wrapper.find('[data-testid="link-signer-scan-form"]').trigger('submit')
      await vi.waitFor(() => expect(wrapper.find('[data-testid="link-signer-deciding"]').exists()).toBe(true))
      expect(wrapper.find('[data-testid="link-signer-scan-form"]').exists()).toBe(false)
      release([])
      await flushPromises()
      expect(wrapper.find('[data-testid="linked-signer-offer"]').exists()).toBe(true)
      expect(wrapper.find('[data-testid="link-signer-deciding"]').exists()).toBe(false)
    })

    it('does not offer it off ports 80 and 443', async () => {
      vi.mocked(signerLoginAllowedHere).mockReturnValue(false)
      const wrapper = await linkByPairing(0)
      expect(wrapper.find('[data-testid="linked-signer-offer"]').exists()).toBe(false)
      expect(rpcClient.call).not.toHaveBeenCalledWith(expect.objectContaining({ method: 'auth.signer.list' }))
    })
  })
})
