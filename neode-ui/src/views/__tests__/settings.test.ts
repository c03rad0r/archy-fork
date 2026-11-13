import { describe, it, expect, vi } from 'vitest'
import { flushPromises, shallowMount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import Settings from '../Settings.vue'
import { searchSettings } from '../settings/settingsSearch'
import { SETTINGS_TABS, MOBILE_SETTINGS_TABS } from '../settings/settingsTabs'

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

describe('Settings beta feedback entry', () => {
  it('puts the explicit entry in Help & Feedback and makes it searchable', () => {
    expect(SETTINGS_TABS.some(tab => tab.id === 'help' && tab.label === 'Help & Feedback')).toBe(true)
    expect(MOBILE_SETTINGS_TABS.some(tab => tab.id === 'help')).toBe(false)
    expect(searchSettings('beta feedback')).toEqual(expect.arrayContaining([
      expect.objectContaining({ id: 'feedback', tab: 'help' }),
    ]))
  })

  it('places both help cards beneath Node details on mobile General', async () => {
    vi.stubGlobal('matchMedia', () => ({ matches: true, addEventListener() {}, removeEventListener() {} }))
    const router = createRouter({ history: createMemoryHistory(), routes: [{ path: '/dashboard/settings', component: Settings }] })
    await router.push('/dashboard/settings?tab=general')
    await router.isReady()
    const wrapper = shallowMount(Settings, { global: { plugins: [createPinia(), router] } })
    const node = wrapper.find('#settings-node')
    const feedback = wrapper.find('#settings-feedback')
    const funds = wrapper.find('#settings-beta-funds')
    expect(node.exists() && feedback.exists() && funds.exists()).toBe(true)
    expect(node.element.compareDocumentPosition(feedback.element) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(feedback.element.compareDocumentPosition(funds.element) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    await router.push('/dashboard/settings?tab=help')
    expect(wrapper.find('[aria-label="General settings"]').exists()).toBe(true)
    wrapper.unmount()
    vi.unstubAllGlobals()
  })

  it('opens review only on action, then closes and restores keyboard focus', async () => {
    const router = createRouter({ history: createMemoryHistory(), routes: [{ path: '/dashboard/settings', component: Settings }] })
    await router.push('/dashboard/settings?tab=help')
    await router.isReady()
    const wrapper = shallowMount(Settings, {
      attachTo: document.body,
      global: {
        plugins: [createPinia(), router],
        stubs: {
          Teleport: false,
          BetaFeedbackReview: {
            props: ['open'], emits: ['close'],
            template: `<section v-if="open" role="dialog" aria-label="Beta feedback"><button aria-label="Close beta feedback" @click="$emit('close')">Close</button></section>`,
          },
        },
      },
    })
    const trigger = wrapper.get('[data-testid="settings-send-beta-feedback"]')
    expect(trigger.text()).toBe('Send beta feedback')
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    await trigger.trigger('click')
    await flushPromises()
    const close = document.querySelector<HTMLButtonElement>('button[aria-label="Close beta feedback"]')
    expect(close).not.toBeNull()
    expect(document.activeElement).toBe(close)
    close!.click()
    await flushPromises()
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    expect(document.activeElement).toBe(trigger.element)
    wrapper.unmount()
  })
})
