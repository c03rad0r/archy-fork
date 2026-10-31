import { mount, type VueWrapper } from '@vue/test-utils'
import { nextTick } from 'vue'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import AppSessionFrame from '../AppSessionFrame.vue'

let wrapper: VueWrapper
let callbacks: FrameRequestCallback[]
let host: HTMLDivElement
beforeEach(() => {
  callbacks = []
  host = document.createElement('div')
  document.body.append(host)
  vi.stubGlobal('requestAnimationFrame', vi.fn((cb: FrameRequestCallback) => {
    callbacks.push(cb)
    return callbacks.length
  }))
})
afterEach(() => { wrapper?.unmount(); host.remove(); vi.unstubAllGlobals(); vi.restoreAllMocks() })
async function create() {
  wrapper = mount(AppSessionFrame, {
    attachTo: host,
    props: { appId: 'first', appUrl: 'https://app.example/', appTitle: 'Test', appIcon: '', loading: false, iframeBlocked: false, mustOpenNewTab: false, autoRetryCount: 0, refreshKey: 0 },
    global: { stubs: { AppLoadingScreen: true, AppSlowLoadNotice: true } },
  })
  await nextTick()
  callbacks.splice(0)
  return wrapper.get('iframe').element as HTMLIFrameElement
}
const transitions = [
  { appId: 'second' },
  { appUrl: 'https://app.example/next?session=2#new' },
  { refreshKey: 1 },
]
for (const type of ['load', 'error']) {
  it.each(transitions)(`rejects obsolete ${type} after %j and accepts the current event`, async props => {
    const old = await create()
    await wrapper.setProps(props)
    const current = wrapper.get('iframe').element
    expect(current).not.toBe(old)
    expect(old.isConnected).toBe(false)
    const emitted = type === 'load' ? 'iframeLoad' : 'iframeError'
    const before = wrapper.emitted(emitted)?.length ?? 0
    old.dispatchEvent(new Event(type))
    expect(wrapper.emitted(emitted)?.length ?? 0).toBe(before)
    // Even reconnecting an obsolete element cannot restore its authority.
    host.append(old)
    old.dispatchEvent(new Event(type))
    expect(wrapper.emitted(emitted)?.length ?? 0).toBe(before)
    current.dispatchEvent(new Event(type))
    expect(wrapper.emitted(emitted)?.length ?? 0).toBe(before + 1)
  })
  it(`rejects ${type} while the exposed frame is disconnected`, async () => {
    const current = await create()
    current.remove()
    const emitted = type === 'load' ? 'iframeLoad' : 'iframeError'
    const before = wrapper.emitted(emitted)?.length ?? 0
    current.dispatchEvent(new Event(type))
    expect(wrapper.emitted(emitted)?.length ?? 0).toBe(before)
  })
  it(`rejects ${type} after blocking and after returning to the same tuple`, async () => {
    const old = await create()
    await wrapper.setProps({ iframeBlocked: true })
    const emitted = type === 'load' ? 'iframeLoad' : 'iframeError'
    const before = wrapper.emitted(emitted)?.length ?? 0
    old.dispatchEvent(new Event(type))
    expect(wrapper.emitted(emitted)?.length ?? 0).toBe(before)
    await wrapper.setProps({ iframeBlocked: false })
    old.dispatchEvent(new Event(type))
    expect(wrapper.emitted(emitted)?.length ?? 0).toBe(before)
    wrapper.get('iframe').element.dispatchEvent(new Event(type))
    expect(wrapper.emitted(emitted)?.length ?? 0).toBe(before + 1)
  })
}
it.each(['before nextTick', 'after nextTick'])('revokes load focus work on replacement %s', async timing => {
  const old = await create()
  const oldFocus = vi.spyOn(old, 'focus')
  old.dispatchEvent(new Event('load'))
  if (timing === 'after nextTick') await nextTick()
  await wrapper.setProps({ appId: 'second' })
  const current = wrapper.get('iframe').element as HTMLIFrameElement
  // Isolate the deferred call from jsdom's synchronous focusin bubbling,
  // which legitimately invokes the host's separate focusIframe handler.
  const currentFocus = vi.spyOn(current, 'focus').mockImplementation(() => {})
  callbacks.splice(0).forEach(cb => cb(0))
  expect(oldFocus).not.toHaveBeenCalled()
  expect(currentFocus).not.toHaveBeenCalled()
  current.dispatchEvent(new Event('load'))
  await nextTick()
  callbacks.splice(0).forEach(cb => cb(0))
  expect(currentFocus).toHaveBeenCalledTimes(1)
})
it('revokes queued load focus on teardown', async () => {
  const current = await create()
  const focus = vi.spyOn(current, 'focus')
  current.dispatchEvent(new Event('load'))
  await nextTick()
  wrapper.unmount()
  callbacks.splice(0).forEach(cb => cb(0))
  expect(focus).not.toHaveBeenCalled()
})
