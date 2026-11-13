import { ref } from 'vue'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { rpcClient } from '@/api/rpc-client'
import { useAppIdentity, type SelectedIdentity } from '../useAppIdentity'

vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))

const alice: SelectedIdentity = {
  id: 'alice-id',
  name: 'Alice',
  did: 'did:key:alice',
  pubkey: 'identity-key',
  nostr_pubkey: 'nostr-key',
}

describe('useAppIdentity explicit identity selection', () => {
  beforeEach(() => {
    localStorage.clear()
    vi.mocked(rpcClient.call).mockResolvedValue({ app_id: 'archipelago-source', did: alice.did, challenge: `archipelago-identity:${Date.now()}`, signature: 'proof' })
  })

  it('waits for IndeeHub to request a choice after its intro, while other apps keep their launch picker', () => {
    const frame = ref({ src: 'https://app.example/', contentWindow: { postMessage: vi.fn() } } as unknown as HTMLIFrameElement)
    const indeehubPicker = ref(false)
    const indeehub = useAppIdentity(ref('indeedhub'), frame, indeehubPicker)
    indeehub.onIframeLoadIdentity()
    expect(indeehubPicker.value).toBe(false)
    indeehub.handleIdentityRequest(true)
    expect(indeehubPicker.value).toBe(true)

    const otherPicker = ref(false)
    useAppIdentity(ref('nostrudel'), frame, otherPicker).onIframeLoadIdentity()
    expect(otherPicker.value).toBe(true)
    expect(rpcClient.call).not.toHaveBeenCalled()
  })

  it('reuses a stored identity normally but reopens the picker for login', async () => {
    localStorage.setItem('archipelago_app_identity_archipelago-source', JSON.stringify(alice))
    const postMessage = vi.fn()
    const frame = ref({ src: 'https://app.example/', contentWindow: { postMessage } } as unknown as HTMLIFrameElement)
    const showPicker = ref(false)
    const identity = useAppIdentity(ref('archipelago-source'), frame, showPicker)

    identity.handleIdentityRequest()
    await vi.waitFor(() => expect(postMessage).toHaveBeenCalledWith(
      expect.objectContaining({ type: 'archipelago:identity', nostr_pubkey: 'nostr-key' }),
      'https://app.example',
    ))

    postMessage.mockClear()
    identity.handleIdentityRequest(true)
    expect(showPicker.value).toBe(true)
    expect(postMessage).not.toHaveBeenCalled()
  })

  it('uses a bounded app login proof and never generic signing on iframe load', async () => {
    localStorage.setItem('archipelago_app_identity_archipelago-source', JSON.stringify(alice))
    const postMessage = vi.fn()
    const identity = useAppIdentity(ref('archipelago-source'), ref({ src: 'https://app.example/', contentWindow: { postMessage } } as unknown as HTMLIFrameElement), ref(false))
    identity.onIframeLoadIdentity()
    await vi.waitFor(() => expect(postMessage).toHaveBeenCalled())
    expect(rpcClient.call).toHaveBeenLastCalledWith({ method: 'identity.app-login', params: { id: alice.id, app_id: 'archipelago-source' } })
    expect(postMessage.mock.calls[0]![0].challenge).toMatch(/^archipelago-identity:\d+$/)
  })

  it.each(['blossom', 'gashboard', 'podsteadr', 'kithmoot'])('returns explicit %s picker selection to its provider without a signed app-login proof or eager picker', async app => {
    const postMessage = vi.fn()
    const frame = ref({ src: 'https://node.example:8191/', contentWindow: { postMessage } } as unknown as HTMLIFrameElement)
    const showPicker = ref(false)
    const identity = useAppIdentity(ref(app), frame, showPicker)
    const selected = { ...alice, nostr_pubkey: 'a'.repeat(64) }

    identity.onIframeLoadIdentity()
    expect(showPicker.value).toBe(false)
    identity.handleIdentityRequest(true)
    expect(showPicker.value).toBe(true)
    identity.onIdentitySelected(selected)
    await vi.waitFor(() => expect(postMessage).toHaveBeenCalledWith({
      type: 'archipelago:identity', nostr_pubkey: selected.nostr_pubkey, display_name: selected.name,
    }, 'https://node.example:8191'))
    expect(showPicker.value).toBe(false)
    expect(rpcClient.call).not.toHaveBeenCalled()
  })

  it('does not send an identity or request a proof for an unrelated app', async () => {
    const postMessage = vi.fn()
    const frame = ref({ src: 'https://node.example:9000/', contentWindow: { postMessage } } as unknown as HTMLIFrameElement)
    const showPicker = ref(false)
    const identity = useAppIdentity(ref('unrelated'), frame, showPicker)
    identity.handleIdentityRequest(true)
    expect(showPicker.value).toBe(false)
    identity.onIdentitySelected({ ...alice, nostr_pubkey: 'a'.repeat(64) })
    await Promise.resolve()
    expect(postMessage).not.toHaveBeenCalled()
    expect(rpcClient.call).not.toHaveBeenCalled()
  })

  it.each(['frame', 'app', 'did', 'epoch', 'navigation'])('discards a stale or mismatched %s proof', async reason => {
    let resolve!: (value: unknown) => void
    vi.mocked(rpcClient.call).mockImplementationOnce(() => new Promise(done => { resolve = done }) as any)
    const postMessage = vi.fn(), app = ref('archipelago-source')
    const frame = ref({ src: 'https://app.example/', contentWindow: { postMessage } } as unknown as HTMLIFrameElement)
    const identity = useAppIdentity(app, frame, ref(false))
    const pending = identity.sendIdentity(alice)
    if (reason === 'frame') frame.value = null as any
    if (reason === 'navigation') frame.value.src = 'https://another.example/'
    if (reason === 'app') app.value = 'nostrudel'
    if (reason === 'epoch') identity.clearRememberedIdentity()
    resolve({ app_id: 'archipelago-source', did: reason === 'did' ? 'another-did' : alice.did, challenge: `archipelago-identity:${Date.now()}`, signature: 'proof' })
    await pending
    expect(postMessage).not.toHaveBeenCalled()
  })

  it('notifies the requesting app when the chooser is cancelled', () => {
    const postMessage = vi.fn()
    const frame = ref({ src: 'https://app.example/', contentWindow: { postMessage } } as unknown as HTMLIFrameElement)
    const showPicker = ref(true)
    const identity = useAppIdentity(ref('archipelago-source'), frame, showPicker)

    identity.cancelIdentitySelection()

    expect(showPicker.value).toBe(false)
    expect(postMessage).toHaveBeenCalledWith({ type: 'archipelago:identity-cancelled' }, '*')
  })

  it('forgets automatic app selection without deleting the node identity', () => {
    localStorage.setItem('archipelago_app_identity_archipelago-source', JSON.stringify(alice))
    localStorage.setItem('unrelated-node-identity', 'preserved')
    const showPicker = ref(true)
    const identity = useAppIdentity(
      ref('archipelago-source'),
      ref(null),
      showPicker,
    )

    identity.clearRememberedIdentity()

    expect(identity.getStoredIdentity()).toBeNull()
    expect(localStorage.getItem('unrelated-node-identity')).toBe('preserved')
    expect(showPicker.value).toBe(false)
  })
})
