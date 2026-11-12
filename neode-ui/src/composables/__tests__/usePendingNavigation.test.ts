import { mount, flushPromises } from '@vue/test-utils'
import { defineComponent, h } from 'vue'
import { createMemoryHistory, createRouter } from 'vue-router'
import { describe, expect, it } from 'vitest'
import { usePendingNavigation } from '../usePendingNavigation'

describe('pending navigation', () => {
  it('distinguishes pending top tabs on the same Settings route', async () => {
    const page = defineComponent({ render: () => null })
    const router = createRouter({ history: createMemoryHistory(), routes: [
      { path: '/settings', component: page },
    ] })
    await router.push('/settings?tab=general')
    let release!: () => void
    const remove = router.beforeResolve(() => new Promise<void>(resolve => { release = resolve }))
    const host = mount(defineComponent({ setup() {
      const pending = usePendingNavigation(router)
      return () => h('output', pending.value ?? 'idle')
    } }))
    const navigation = router.push('/settings?tab=security')
    await flushPromises()
    expect(host.text()).toBe('/settings?tab=security')
    release()
    await navigation
    await flushPromises()
    expect(host.text()).toBe('idle')
    remove()
    host.unmount()
  })
  it('does not let an earlier cancelled route clear a newer pending tap', async () => {
    const page = defineComponent({ render: () => null })
    let first!: (value: typeof page) => void
    let second!: (value: typeof page) => void
    const router = createRouter({ history: createMemoryHistory(), routes: [
      { path: '/', component: page },
      { path: '/first', component: () => new Promise<typeof page>(resolve => { first = resolve }) },
      { path: '/second', component: () => new Promise<typeof page>(resolve => { second = resolve }) },
    ] })
    await router.push('/')
    const host = mount(defineComponent({ setup() {
      const pending = usePendingNavigation(router)
      return () => h('output', pending.value ?? 'idle')
    } }))
    const a = router.push('/first')
    await flushPromises()
    const b = router.push('/second')
    await flushPromises()
    first(page)
    await a
    await flushPromises()
    expect(host.text()).toBe('/second')
    second(page)
    await b
    await flushPromises()
    expect(host.text()).toBe('idle')
    host.unmount()
  })
  it('acknowledges a slow route, then clears only after code loads', async () => {
    const page = defineComponent({ render: () => null })
    let finish!: (value: typeof page) => void
    const router = createRouter({ history: createMemoryHistory(), routes: [
      { path: '/', component: page },
      { path: '/slow', component: () => new Promise<typeof page>(resolve => { finish = resolve }) },
    ] })
    await router.push('/')
    const host = mount(defineComponent({ setup() {
      const pending = usePendingNavigation(router)
      return () => h('output', pending.value ?? 'idle')
    } }))
    const navigation = router.push('/slow')
    await flushPromises()
    expect(host.text()).toBe('/slow')
    expect(router.currentRoute.value.path).toBe('/')
    finish(page)
    await navigation
    await flushPromises()
    expect(host.text()).toBe('idle')
    host.unmount()
  })
})
