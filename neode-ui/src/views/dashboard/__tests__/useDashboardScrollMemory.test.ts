import { mount } from '@vue/test-utils'
import { defineComponent, h, nextTick } from 'vue'
import { createMemoryHistory, createRouter, useRoute } from 'vue-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { useDashboardScrollMemory } from '../useDashboardScrollMemory'
import { wrapperFor } from '../dashboardViewWrappers'

const Stub = { template: '<div />' }
const routes = [
  '/dashboard/apps', '/dashboard/apps/:id', '/dashboard/apps/:id/details',
  '/dashboard/marketplace', '/dashboard/marketplace/:id',
  '/dashboard/settings', '/dashboard/cloud', '/dashboard/cloud/:id',
].map(path => ({ path, component: Stub }))

async function fixture(start: string, width = 1280) {
  const router = createRouter({ history: createMemoryHistory(), routes })
  await router.push(start)
  await router.isReady()
  const Host = defineComponent({
    setup() {
      const route = useRoute()
      useDashboardScrollMemory()
      return () => h(wrapperFor(route.path), {
        'data-dashboard-route': route.path,
        mobileTabPaddingTop: width === 320 ? 56 : null,
      }, { default: () => h('div') })
    },
  })
  const wrapper = mount(Host, { attachTo: document.body, global: { plugins: [router] } })
  const panel = () => wrapper.find<HTMLElement>('.dashboard-scroll-panel').element
  async function go(path: string) {
    await router.push(path)
    await nextTick()
    await new Promise(resolve => setTimeout(resolve, 8))
  }
  async function back() {
    router.back()
    await new Promise(resolve => setTimeout(resolve, 8))
    await nextTick()
  }
  return { router, wrapper, panel, go, back }
}

afterEach(() => {
  document.body.innerHTML = ''
  vi.unstubAllGlobals()
})

describe('dashboard route scroll memory', () => {
  it('identifies the active route through the existing wrapper root', () => {
    const wrapper = mount(wrapperFor('/dashboard/apps/one'), {
      attrs: { 'data-dashboard-route': '/dashboard/apps/one' },
      slots: { default: '<div>detail</div>' },
    })
    expect(wrapper.attributes('data-dashboard-route')).toBe('/dashboard/apps/one')
    expect(wrapper.find('.dashboard-scroll-panel').exists()).toBe(true)
    wrapper.unmount()
  })
  it.each([320, 1280])('restores nested Back and resets on top-level switch at %ipx', async width => {
    const f = await fixture('/dashboard/apps', width)
    try {
      f.panel().scrollTop = 360
      await f.go('/dashboard/apps/one')
      expect(f.panel().scrollTop).toBe(0)
      f.panel().scrollTop = 190
      await f.go('/dashboard/apps/one/details')
      expect(f.panel().scrollTop).toBe(0)
      await f.back()
      expect(f.panel().scrollTop).toBe(190)
      await f.back()
      expect(f.panel().scrollTop).toBe(360)
      await f.go('/dashboard/settings')
      expect(f.panel().scrollTop).toBe(0)
      await f.go('/dashboard/apps')
      expect(f.panel().scrollTop).toBe(0)
    } finally { f.wrapper.unmount() }
  })

  it('restores Settings category position and leaves explicit search anchor scroll alone', async () => {
    const f = await fixture('/dashboard/settings?tab=general')
    try {
      f.panel().scrollTop = 220
      await f.go('/dashboard/settings?tab=security')
      expect(f.panel().scrollTop).toBe(0)
      f.panel().scrollTop = 150
      await f.back()
      expect(f.panel().scrollTop).toBe(220)
      await f.go('/dashboard/settings?tab=general#settings-interface')
      f.panel().scrollTop = 500 // Settings owns scrollIntoView for this anchor.
      await f.back()
      expect(f.panel().scrollTop).toBe(220)
    } finally { f.wrapper.unmount() }
  })

  it('restores the App Store category list after an app detail Back', async () => {
    const f = await fixture('/dashboard/marketplace?category=nostr', 320)
    try {
      f.panel().scrollTop = 280
      await f.go('/dashboard/marketplace/example-app')
      expect(f.panel().scrollTop).toBe(0)
      await f.back()
      expect(f.panel().scrollTop).toBe(280)
    } finally { f.wrapper.unmount() }
  })

  it('leaves Cloud folder-to-folder restoration to its existing controller', async () => {
    const f = await fixture('/dashboard/cloud')
    try {
      f.panel().scrollTop = 100
      await f.go('/dashboard/cloud/folder')
      // The synthetic route has no Cloud controller; this controller must
      // leave the new panel untouched so Cloud can restore its own position.
      expect(f.panel().scrollTop).toBe(0)
    } finally { f.wrapper.unmount() }
  })
})
