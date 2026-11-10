import { describe, it, expect } from 'vitest'
import { shallowMount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import Settings from '../Settings.vue'

describe('Settings View', () => {
  it('keeps account security and system maintenance reachable in their categories', async () => {
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [{ path: '/dashboard/settings', component: Settings }],
    })
    await router.push('/dashboard/settings')
    await router.isReady()
    const wrapper = shallowMount(Settings, { global: { plugins: [createPinia(), router] } })
    expect(wrapper.findComponent({ name: 'AccountInfoSection' }).exists()).toBe(true)
    await router.push('/dashboard/settings?tab=security')
    expect(wrapper.findComponent({ name: 'AccountSection' }).exists()).toBe(true)
    expect(wrapper.findComponent({ name: 'SystemUpdatesSection' }).exists()).toBe(false)
    await router.push('/dashboard/settings?tab=system')
    expect(wrapper.findComponent({ name: 'SystemUpdatesSection' }).exists()).toBe(true)
    expect(wrapper.findComponent({ name: 'SystemDangerZone' }).exists()).toBe(true)
    expect(wrapper.findComponent({ name: 'AccountSection' }).exists()).toBe(false)
    wrapper.unmount()
  })
})
