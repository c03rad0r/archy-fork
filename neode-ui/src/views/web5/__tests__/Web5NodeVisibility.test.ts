import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import Web5NodeVisibility from '../Web5NodeVisibility.vue'
import { rpcClient } from '@/api/rpc-client'

enableAutoUnmount(afterEach)
const leave = vi.hoisted(() => ({ callback: () => {} }))
vi.mock('vue-router', () => ({ useRoute: () => undefined, onBeforeRouteLeave: (fn: () => void) => { leave.callback = fn } }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: {
  nostrDiscoveryStatus: vi.fn(), handshakeDiscover: vi.fn(), call: vi.fn(),
} }))

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>(r => { resolve = r })
  return { promise, resolve }
}
function setup() {
  return mount(Web5NodeVisibility, { props: { showStagger: false }, global: { stubs: { Teleport: true } } })
}
describe('Web5 discovery lifecycle', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    vi.mocked(rpcClient.call).mockResolvedValue({ visibility: 'public' })
  })
  it('does not launch discovery when visibility completes after leaving', async () => {
    const status = deferred<{ enabled: boolean }>()
    vi.mocked(rpcClient.nostrDiscoveryStatus).mockReturnValue(status.promise)
    const wrapper = setup()
    const job = (wrapper.vm as unknown as { loadVisibility: () => Promise<void> }).loadVisibility()
    const signal = vi.mocked(rpcClient.nostrDiscoveryStatus).mock.calls[0]![0]!
    leave.callback()
    expect(signal.aborted).toBe(true)
    status.resolve({ enabled: true })
    await job
    expect(rpcClient.handshakeDiscover).not.toHaveBeenCalled()
  })
  it('cancels discovery on route leave and ignores late results', async () => {
    vi.mocked(rpcClient.nostrDiscoveryStatus).mockResolvedValue({ enabled: true })
    const scan = deferred<{ nodes: [] }>()
    vi.mocked(rpcClient.handshakeDiscover).mockReturnValue(scan.promise)
    const wrapper = setup()
    await (wrapper.vm as unknown as { loadVisibility: () => Promise<void> }).loadVisibility()
    const signal = vi.mocked(rpcClient.handshakeDiscover).mock.calls[0]![0]!
    leave.callback()
    expect(signal.aborted).toBe(true)
    scan.resolve({ nodes: [] })
    await flushPromises()
    expect(wrapper.text()).not.toContain('Searching…')
  })
})
