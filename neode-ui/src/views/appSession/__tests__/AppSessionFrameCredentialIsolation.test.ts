import { mount } from '@vue/test-utils'
import { describe, expect, it, vi } from 'vitest'
import AppSessionFrame from '../AppSessionFrame.vue'

function mountFrame(appUrl: string) {
  return mount(AppSessionFrame, {
    props: {
      appUrl,
      appId: 'test-app',
      appTitle: 'Test',
      appIcon: '',
      loading: false,
      iframeBlocked: false,
      mustOpenNewTab: false,
      autoRetryCount: 0,
      refreshKey: 0,
    },
    global: { stubs: { AppLoadingScreen: true, AppSlowLoadNotice: true } },
  })
}

describe('mounted app credential isolation', () => {
  it('forces dashboard-origin app paths into an opaque sandbox', () => {
    vi.stubGlobal('location', new URL('https://node.example/dashboard'))
    const wrapper = mountFrame('/app/untrusted/')
    expect(wrapper.get('iframe').attributes('sandbox')).toBe(
      'allow-scripts allow-forms allow-downloads allow-modals allow-popups allow-popups-to-escape-sandbox',
    )
    wrapper.unmount()
    vi.unstubAllGlobals()
  })

  it('does not change the storage origin of already cross-origin app ports', () => {
    vi.stubGlobal('location', new URL('https://node.example/dashboard'))
    const wrapper = mountFrame('https://node.example:8337/')
    expect(wrapper.get('iframe').attributes('sandbox')).toBeUndefined()
    wrapper.unmount()
    vi.unstubAllGlobals()
  })
})
