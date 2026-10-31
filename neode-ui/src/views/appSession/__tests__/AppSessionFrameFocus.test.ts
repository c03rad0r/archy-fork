import { mount, type VueWrapper } from '@vue/test-utils'
import { nextTick } from 'vue'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import AppSessionFrame from '../AppSessionFrame.vue'

let wrapper: VueWrapper
let callbacks: FrameRequestCallback[]
beforeEach(() => {
  callbacks = []
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => callbacks.push(cb))
})
afterEach(() => { wrapper?.unmount(); document.body.innerHTML = ''; vi.unstubAllGlobals(); vi.restoreAllMocks() })
async function create(visible = true) {
  wrapper = mount(AppSessionFrame, { attachTo: document.body,
    props: { visible, appId: 'first', appUrl: 'https://app.example/', appTitle: 'Test', appIcon: '', loading: false, iframeBlocked: false, mustOpenNewTab: false, autoRetryCount: 0, refreshKey: 0 },
    global: { stubs: { AppLoadingScreen: true, AppSlowLoadNotice: true } },
  })
  await nextTick()
  return wrapper.get('iframe').element as HTMLIFrameElement
}
function drain() { callbacks.splice(0).forEach(cb => cb(0)) }
it('hidden initial and load callbacks cannot focus the retained frame; visible load can', async () => {
  const frame = await create(false), focus = vi.spyOn(frame, 'focus').mockImplementation(() => {})
  drain()
  frame.dispatchEvent(new Event('load')); await nextTick(); drain()
  expect(focus).not.toHaveBeenCalled()
  expect(wrapper.emitted('iframeLoad')).toHaveLength(1)
  await wrapper.setProps({ visible: true })
  expect(wrapper.get('iframe').element).toBe(frame)
  frame.dispatchEvent(new Event('load')); await nextTick(); drain()
  expect(focus).toHaveBeenCalledWith({ preventScroll: true })
})
it.each(['before nextTick', 'after nextTick'])('hide retires queued visible focus %s even after reopen', async timing => {
  const frame = await create(); drain()
  const focus = vi.spyOn(frame, 'focus').mockImplementation(() => {})
  frame.dispatchEvent(new Event('load'))
  if (timing === 'after nextTick') await nextTick()
  await wrapper.setProps({ visible: false }); await wrapper.setProps({ visible: true }); drain()
  expect(focus).not.toHaveBeenCalled()
  frame.dispatchEvent(new Event('load')); await nextTick(); drain()
  expect(focus).toHaveBeenCalledTimes(1)
})
it('pointer and focusin require visible current connected ownership', async () => {
  const frame = await create(false); drain()
  const focus = vi.spyOn(frame, 'focus').mockImplementation(() => {})
  const host = wrapper.get('.app-session-frame-scroll-host')
  await host.trigger('pointerdown'); await host.trigger('focusin')
  expect(focus).not.toHaveBeenCalled()
  await wrapper.setProps({ visible: true })
  await host.trigger('pointerdown'); await host.trigger('focusin')
  expect(focus).toHaveBeenCalledTimes(2)
  frame.remove(); await host.trigger('pointerdown')
  expect(focus).toHaveBeenCalledTimes(2)
})
it('queued initial focus cannot transfer to a replacement frame', async () => {
  const old = await create(), oldFocus = vi.spyOn(old, 'focus').mockImplementation(() => {})
  await wrapper.setProps({ appId: 'second' })
  const current = wrapper.get('iframe').element as HTMLIFrameElement
  const focus = vi.spyOn(current, 'focus').mockImplementation(() => {})
  drain(); expect(oldFocus).not.toHaveBeenCalled(); expect(focus).not.toHaveBeenCalled()
  current.dispatchEvent(new Event('load')); await nextTick(); drain()
  expect(focus).toHaveBeenCalledTimes(1)
})
