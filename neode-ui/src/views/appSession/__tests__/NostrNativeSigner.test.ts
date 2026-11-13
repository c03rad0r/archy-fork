import { shallowMount } from '@vue/test-utils'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import NostrTabSigner from '@/views/NostrTabSigner.vue'

type NativeHost = { postMessage: ReturnType<typeof vi.fn>; onmessage?: (event: { data: string }) => void }
const nativeWindow = window as Window & { ArchipelagoSignerHost?: NativeHost }

beforeEach(() => {
  localStorage.clear()
  window.history.replaceState({}, '', '/nostr-signer?native=1')
})
afterEach(() => {
  delete nativeWindow.ArchipelagoSignerHost
  window.history.replaceState({}, '', '/nostr-signer')
  vi.restoreAllMocks()
})

it('accepts only native INIT for a known exact app origin, ACKs it and ignores DOM messages', async () => {
  const host: NativeHost = { postMessage: vi.fn() }
  nativeWindow.ArchipelagoSignerHost = host
  const wrapper = shallowMount(NostrTabSigner)
  try {
    const send = (data: Record<string, unknown>) => host.onmessage?.({ data: JSON.stringify(data) })
    const session = '0123456789abcdef0123456789abcdef'
    window.dispatchEvent(new MessageEvent('message', {
      data: { type: 'archipelago:signer-init', appId: 'blossom', appOrigin: 'http://localhost:8191', session },
      origin: window.location.origin,
    }))
    expect(host.postMessage).not.toHaveBeenCalledWith(JSON.stringify({ type: 'archipelago:signer-initialized', session }))
    send({ type: 'archipelago:signer-init', appId: 'blossom', appOrigin: 'http://localhost:7778', session })
    expect(host.postMessage).not.toHaveBeenCalledWith(JSON.stringify({ type: 'archipelago:signer-initialized', session }))
    send({ type: 'archipelago:signer-init', appId: 'blossom', appName: 'Blossom', appOrigin: 'http://localhost:8191', session })
    expect(host.postMessage).toHaveBeenCalledWith(JSON.stringify({ type: 'archipelago:signer-initialized', session }))
    expect(host.postMessage).not.toHaveBeenCalledWith(JSON.stringify({ type: 'archipelago:signer-show' }))
    send({ type: 'archipelago:signer-cancel', session: 'wrong-session' })
    send({ type: 'archipelago:signer-select-identity' })
    await nextTick()
    expect(wrapper.findComponent({ name: 'NostrIdentityPicker' }).props('show')).toBe(true)
    expect(host.postMessage).toHaveBeenCalledWith(JSON.stringify({ type: 'archipelago:signer-show' }))
    send({ type: 'archipelago:signer-cancel', session })
    await nextTick()
    expect(wrapper.findComponent({ name: 'NostrIdentityPicker' }).props('show')).toBe(false)
    const count = host.postMessage.mock.calls.length
    send({ type: 'archipelago:signer-select-identity' })
    expect(host.postMessage.mock.calls.length).toBe(count)
  } finally { wrapper.unmount() }
})

it('does not let a remembered identity bypass a queued explicit native chooser', async () => {
  localStorage.setItem('archipelago_app_identity_blossom', JSON.stringify({
    id: 'remembered', name: 'Remembered', nostr_pubkey: 'a'.repeat(64),
  }))
  const host: NativeHost = { postMessage: vi.fn() }
  nativeWindow.ArchipelagoSignerHost = host
  const wrapper = shallowMount(NostrTabSigner)
  try {
    const session = 'abcdef0123456789abcdef0123456789'
    const send = (data: Record<string, unknown>) => host.onmessage?.({ data: JSON.stringify(data) })
    send({ type: 'archipelago:signer-init', appId: 'blossom', appName: 'Blossom', appOrigin: 'http://localhost:8191', session })
    expect(host.postMessage.mock.calls.map(call => JSON.parse(call[0]).type)).toEqual([
      'archipelago:signer-ready', 'archipelago:signer-initialized',
    ])
    send({ type: 'archipelago:signer-select-identity', force: true })
    await nextTick()
    expect(wrapper.findComponent({ name: 'NostrIdentityPicker' }).props('show')).toBe(true)
    expect(host.postMessage.mock.calls.map(call => JSON.parse(call[0]).type)).toEqual([
      'archipelago:signer-ready', 'archipelago:signer-initialized', 'archipelago:signer-show',
    ])
  } finally { wrapper.unmount() }
})
