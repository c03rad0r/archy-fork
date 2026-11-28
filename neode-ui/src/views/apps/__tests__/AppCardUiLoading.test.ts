import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import { PackageState, type PackageDataEntry } from '@/types/api'
import AppCard from '../AppCard.vue'

const i18n = createI18n({ legacy: false, locale: 'en', messages: { en: { common: {
  uninstall: 'Uninstall', launch: 'Launch', start: 'Start', stop: 'Stop', restart: 'Restart',
} } } })

function packageFor(id: string, uiReady: boolean): PackageDataEntry {
  return {
    state: PackageState.Running,
    'ui-ready': uiReady,
    manifest: {
      id, title: id, version: '1.0.0',
      description: { short: 'App', long: '' },
      interfaces: { main: { ui: true } },
    },
  } as unknown as PackageDataEntry
}

describe('App card UI readiness', () => {
  it('keeps a stopped Portainer on its Start path', () => {
    const pkg = { ...packageFor('portainer', false), state: PackageState.Stopped }
    const wrapper = mount(AppCard, {
      props: { id: 'portainer', pkg, index: 0, showStagger: false, isLoading: false, isUninstalling: false },
      global: { plugins: [i18n], mocks: { $ver: (value: string) => value } },
    })
    expect(wrapper.text()).toContain('App is stopped. Start it to open it.')
    expect(wrapper.text()).not.toContain('UI Loading')
    expect(wrapper.find('button[title="Start"]').exists()).toBe(true)
    wrapper.unmount()
  })

  it.each(['Stopping containers (2/7)', 'Cleaning up volumes', 'Removing app data'])(
    'shows the current uninstall stage %s without inventing a percent complete', (stage) => {
      const pkg = { ...packageFor('vaultwarden', true), state: PackageState.Removing, 'uninstall-stage': stage }
      const wrapper = mount(AppCard, {
        props: { id: 'vaultwarden', pkg, index: 0, showStagger: false, isLoading: false, isUninstalling: true },
        global: { plugins: [i18n], mocks: { $ver: (value: string) => value } },
      })
      expect(wrapper.get('[role="status"]').text()).toBe(stage)
      expect(wrapper.text()).not.toMatch(/\d+%/)
      wrapper.unmount()
    },
  )

  for (const id of ['portainer', 'gitea']) {
    it(`${id} shows a disabled Launch-style button until its UI is ready`, async () => {
      const wrapper = mount(AppCard, {
        props: { id, pkg: packageFor(id, false), index: 0, showStagger: false, isLoading: false, isUninstalling: false },
        global: { plugins: [i18n], mocks: { $ver: (value: string) => value } },
      })
      const loading = wrapper.get('button:disabled')
      expect(loading.text()).toBe('UI Loading')
      expect(loading.classes()).toContain('glass-button')
      expect(loading.attributes('aria-busy')).toBe('true')
      expect(loading.find('svg.animate-spin[aria-hidden="true"]').exists()).toBe(true)
      expect(wrapper.text()).not.toContain('Web UI not ready:')
      await loading.trigger('click')
      expect(wrapper.emitted('launch')).toBeUndefined()

      await wrapper.setProps({ pkg: packageFor(id, true) })
      const launch = wrapper.get('[data-controller-launch-btn]')
      expect(launch.text()).toBe('Launch')
      expect(launch.attributes('disabled')).toBeUndefined()
      expect(wrapper.find('[data-ui-loading-button]').exists()).toBe(false)
      expect(launch.classes()).toContain('glass-button')
      await launch.trigger('click')
      expect(wrapper.emitted('launch')).toEqual([[id]])
      wrapper.unmount()
    })
  }
})
