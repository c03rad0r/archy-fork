import { mount, type VueWrapper } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import AppSessionFrame from '../AppSessionFrame.vue'

let frame: VueWrapper
beforeEach(() => {
  vi.stubGlobal('requestAnimationFrame', vi.fn(() => 1))
  vi.stubGlobal('location', new URL('https://dashboard.example/'))
})
afterEach(() => {
  frame?.unmount()
  vi.unstubAllGlobals()
})
function mountFrame() {
  frame = mount(AppSessionFrame, {
    attachTo: document.body,
    props: {
      appUrl: 'https://app.example/', appId: 'alby', appTitle: 'Alby', appIcon: '',
      loading: false, iframeBlocked: false, mustOpenNewTab: false,
      autoRetryCount: 0, refreshKey: 0,
    },
    global: { stubs: { AppLoadingScreen: true, AppSlowLoadNotice: true } },
  })
  return frame
}

describe('AppSessionFrame authority lifetime', () => {
  it('grants and revokes the legacy fullscreen attribute with the verified permission', async () => {
    mountFrame()
    expect(frame.get('iframe').attributes('allowfullscreen')).toBeUndefined()
    await frame.setProps({ iframePermissions: "fullscreen 'src'" })
    expect(frame.get('iframe').attributes('allowfullscreen')).toBeDefined()
    expect(frame.get('iframe').attributes('allow')).toBe("clipboard-write 'src'; fullscreen 'src'")
    await frame.setProps({ iframePermissions: '' })
    expect(frame.get('iframe').attributes('allowfullscreen')).toBeUndefined()
    expect(frame.get('iframe').attributes('allow')).toBe("clipboard-write 'src'")
  })

  it('replaces the old browsing context when the app origin changes', async () => {
    mountFrame()
    const previous = frame.get('iframe').element as HTMLIFrameElement
    const previousWindow = previous.contentWindow
    await frame.setProps({ appUrl: 'https://replacement.example/' })
    const current = frame.get('iframe').element as HTMLIFrameElement
    expect(current).not.toBe(previous)
    expect(current.contentWindow).not.toBe(previousWindow)
    expect(current.getAttribute('allow')).toBe("clipboard-write 'src'")
  })

  it('replaces the context for a different app even at the same URL', async () => {
    mountFrame()
    const previous = frame.get('iframe').element
    await frame.setProps({ appId: 'replacement' })
    expect(frame.get('iframe').element).not.toBe(previous)
  })

  it('applies the accepted opaque sandbox when returning to the dashboard origin', async () => {
    mountFrame()
    const previous = frame.get('iframe').element
    await frame.setProps({ appUrl: '/app/alby/' })
    expect(frame.get('iframe').element).not.toBe(previous)
    expect(frame.get('iframe').attributes('sandbox')).toBe(
      'allow-scripts allow-forms allow-downloads allow-modals allow-popups allow-popups-to-escape-sandbox',
    )
    expect(frame.get('iframe').attributes('allow')).toBe("clipboard-write 'src'")
  })

  it('keeps a cross-port app frame on its own origin after an opaque fallback', async () => {
    mountFrame()
    expect(frame.get('iframe').attributes('sandbox')).toBeUndefined()
    await frame.setProps({ appUrl: '/app/alby/' })
    expect(frame.get('iframe').attributes('sandbox')).toBe(
      'allow-scripts allow-forms allow-downloads allow-modals allow-popups allow-popups-to-escape-sandbox',
    )
    expect(frame.get('iframe').attributes('sandbox')).not.toContain('allow-same-origin')
    await frame.setProps({ appUrl: 'https://app.example:8337/app/alby/' })
    expect(frame.get('iframe').attributes('sandbox')).toBeUndefined()
    expect(frame.get('iframe').attributes('allow')).toBe("clipboard-write 'src'")
  })

  it.each([{ iframeBlocked: true }, { uiReadyBlocked: true }, { appUrl: '' }])(
    'destroys the context when its caller revokes rendering with %j', async (props) => {
      mountFrame()
      const previous = frame.get('iframe').element
      await frame.setProps(props)
      expect(frame.find('iframe').exists()).toBe(false)
      expect(previous.isConnected).toBe(false)
    },
  )

  it('destroys the context on host teardown', () => {
    mountFrame()
    const previous = frame.get('iframe').element
    frame.unmount()
    expect(previous.isConnected).toBe(false)
  })

  it('preserves the frame for unrelated presentation changes', async () => {
    mountFrame()
    const previous = frame.get('iframe').element
    await frame.setProps({ loading: false, slowLoad: true, appTitle: 'Alby Hub' })
    expect(frame.get('iframe').element).toBe(previous)
  })

  it('retains explicit blocked feedback and the existing user-triggered tab fallback', async () => {
    mountFrame()
    await frame.setProps({ iframeBlocked: true, blockedReason: 'Session expired. Sign in again.', blockedTitle: 'Sign-in required' })
    expect(frame.text()).toContain('Session expired. Sign in again.')
    expect(frame.emitted('openNewTabAndBack')).toBeUndefined()
    const button = frame.findAll('button').find(button => button.text().includes('Open in new tab'))!
    await button.trigger('click')
    expect(frame.emitted('openNewTabAndBack')).toHaveLength(1)
  })
})
