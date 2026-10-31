import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { flushPromises, mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import CLIPopup from '../CLIPopup.vue'
import { useCLIStore } from '@/stores/cli'

const terminal = vi.hoisted(() => ({ write: vi.fn(), reset: vi.fn(), dispose: vi.fn() }))
vi.mock('@xterm/xterm', () => ({ Terminal: class {
  cols = 80; rows = 24
  write = terminal.write; reset = terminal.reset; dispose = terminal.dispose
  element?: HTMLElement
  open(parent: HTMLElement) {
    if (this.element) return
    this.element = document.createElement('div'); this.element.className = 'xterm'
    parent.appendChild(this.element)
  }
  loadAddon() {} onData() {} focus() {} blur() {} scrollToBottom() {} refresh() {}
} }))
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit() {} } }))
vi.mock('@/composables/useNavSounds', () => ({ playNavSound: vi.fn() }))
class Socket {
  static instances: Socket[] = []
  static OPEN = 1
  readyState = 0
  onopen?: () => void
  onclose?: (event: { code: number }) => void
  onerror?: () => void
  onmessage?: (event: { data: string }) => void
  send = vi.fn()
  close = vi.fn(() => { this.readyState = 3; this.onclose?.({ code: 1000 }) })
  url: string
  constructor(url: string) { this.url = url; Socket.instances.push(this) }
}
const session = { id: 'session-a', name: 'Workspace', workspace: '/fixture', state: 'running', updated_at: 1 }
const response = (value: unknown) => ({ ok: true, json: async () => value })
function pending<T>() { let resolve!: (value: T) => void; const promise = new Promise<T>(done => { resolve = done }); return { promise, resolve } }
const fetcher = vi.fn()
let wrapper: ReturnType<typeof mount>
let store: ReturnType<typeof useCLIStore>
async function open() { store.isOpen = true; await nextTick(); await flushPromises() }
beforeEach(() => {
  vi.clearAllMocks(); fetcher.mockReset(); Socket.instances = []
  vi.stubGlobal('fetch', fetcher); vi.stubGlobal('WebSocket', Socket)
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} })
  const pinia = createPinia(); setActivePinia(pinia); store = useCLIStore()
  wrapper = mount(CLIPopup, { global: { plugins: [pinia], stubs: { Teleport: true, Transition: true } } })
})
afterEach(() => { wrapper.unmount(); vi.useRealTimers(); vi.unstubAllGlobals() })

describe('terminal connection lifecycle', () => {
  it('does not attach a late session list after closing', async () => {
    const request = pending<ReturnType<typeof response>>()
    fetcher.mockReturnValueOnce(request.promise)
    await open(); store.close(); await nextTick()
    request.resolve(response([session])); await flushPromises()
    expect(Socket.instances).toHaveLength(0)
  })
  it('does not attach a late session list after unmount', async () => {
    const request = pending<ReturnType<typeof response>>()
    fetcher.mockReturnValueOnce(request.promise)
    await open(); wrapper.unmount()
    request.resolve(response([session])); await flushPromises()
    expect(Socket.instances).toHaveLength(0)
  })
  it('ignores queued output and open events after disconnecting', async () => {
    fetcher.mockResolvedValue(response([session])); await open()
    const socket = Socket.instances[0]!
    store.close(); await nextTick()
    socket.onopen?.()
    socket.onmessage?.({ data: JSON.stringify({ type: 'output', data: 'late output' }) })
    expect(terminal.write).not.toHaveBeenCalled()
    expect(socket.send).not.toHaveBeenCalled()
  })
  it('creates at most one session while its response is pending and never attaches after close', async () => {
    fetcher.mockResolvedValueOnce(response([]))
    const creation = pending<ReturnType<typeof response>>()
    fetcher.mockReturnValueOnce(creation.promise)
    await open()
    const button = wrapper.findAll('button').find(item => item.text() === 'New')!
    await button.trigger('click'); await button.trigger('click')
    expect(fetcher).toHaveBeenCalledTimes(2) // one list, one create; no blind POST retry
    expect(button.attributes('disabled')).toBeDefined()
    store.close(); await nextTick()
    creation.resolve(response(session)); await flushPromises()
    expect(Socket.instances).toHaveLength(0)
  })
  it('reconnects the same existing session after a transient close, without a creation POST', async () => {
    fetcher.mockResolvedValue(response([session])); await open()
    vi.useFakeTimers()
    Socket.instances[0]!.onclose?.({ code: 1006 })
    await vi.advanceTimersByTimeAsync(1000)
    expect(Socket.instances).toHaveLength(2)
    expect(Socket.instances[1]!.url).toBe(Socket.instances[0]!.url)
    expect(fetcher).toHaveBeenCalledTimes(1)
    store.close(); await nextTick()
    await vi.advanceTimersByTimeAsync(60000)
    expect(Socket.instances).toHaveLength(2)
  })
  it('stops after five retries without usable terminal output', async () => {
    fetcher.mockResolvedValue(response([session])); await open()
    vi.useFakeTimers()
    for (const delay of [1000, 2000, 4000, 8000, 15000]) {
      Socket.instances[Socket.instances.length - 1]!.onclose?.({ code: 1006 })
      await vi.advanceTimersByTimeAsync(delay)
    }
    expect(Socket.instances).toHaveLength(6)
    Socket.instances[5]!.onclose?.({ code: 1006 }); await nextTick()
    await vi.advanceTimersByTimeAsync(60000)
    expect(Socket.instances).toHaveLength(6)
    expect(wrapper.text()).toContain('your server session is preserved')
    expect(fetcher).toHaveBeenCalledTimes(1)
  })
  it('ignores an old connection after changing the selected session', async () => {
    fetcher.mockResolvedValue(response([session, { ...session, id: 'session-b' }])); await open()
    const old = Socket.instances[0]!
    await wrapper.get('select').setValue('session-b')
    expect(Socket.instances[1]!.url).toContain('session=session-b')
    old.onmessage?.({ data: JSON.stringify({ type: 'output', data: 'old session' }) })
    expect(terminal.write).not.toHaveBeenCalled()
    Socket.instances[1]!.onmessage?.({ data: JSON.stringify({ type: 'output', data: 'current session' }) })
    expect(terminal.write).toHaveBeenCalledWith('current session', expect.any(Function))
  })
  it('recovers an ambiguous create through a list, never an automatic POST retry', async () => {
    fetcher.mockResolvedValueOnce(response([])).mockRejectedValueOnce(new Error('Reply lost'))
      .mockResolvedValueOnce(response([session]))
    await open()
    await wrapper.findAll('button').find(button => button.text() === 'New')!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('Reply lost')
    await wrapper.findAll('button').find(button => button.text() === 'Retry')!.trigger('click')
    await flushPromises()
    expect(fetcher.mock.calls.filter(call => call[1]?.method === 'POST')).toHaveLength(1)
    expect(Socket.instances).toHaveLength(1)
    expect(Socket.instances[0]!.url).toContain('session=session-a')
  })
  it('reattaches the existing renderer when the popup is reopened', async () => {
    fetcher.mockResolvedValue(response([session])); await open()
    const renderer = wrapper.get('.xterm').element
    store.close(); await nextTick()
    expect(wrapper.find('.xterm').exists()).toBe(false)
    await open()
    expect(wrapper.get('.xterm').element).toBe(renderer)
  })
  it('does not retry a policy/authentication refusal', async () => {
    fetcher.mockResolvedValue(response([session])); await open()
    vi.useFakeTimers()
    Socket.instances[0]!.onclose?.({ code: 1008 }); await nextTick()
    await vi.advanceTimersByTimeAsync(60000)
    expect(Socket.instances).toHaveLength(1)
    expect(wrapper.text()).toContain('Terminal access was refused')
  })
})
