import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import { PackageState, type PackageDataEntry } from '@/types/api'
import AppCard from '../AppCard.vue'

function card(deployedRevision?: string) {
  const pkg = {
    state: PackageState.Running,
    manifest: {
      id: 'indeedhub', title: 'IndeeHub', version: '1.0.0',
      description: { short: 'Signed films', long: '' },
    },
    'deployed-revision': deployedRevision,
  } as PackageDataEntry
  const i18n = createI18n({ legacy: false, locale: 'en', messages: { en: { common: {
    uninstall: 'Uninstall', launch: 'Launch', stop: 'Stop', restart: 'Restart',
  } } } })
  return mount(AppCard, {
    props: { id: 'indeedhub', pkg, index: 0, showStagger: false, isLoading: false, isUninstalling: false },
    global: { plugins: [i18n], mocks: { $ver: (value: string) => value } },
  })
}

describe('IndeeHub installed revision', () => {
  it('shows the verified node revision instead of the catalog version', () => {
    const wrapper = card('r39')
    expect(wrapper.text()).toContain('Installed r39')
    expect(wrapper.text()).not.toContain('1.0.0')
  })

  it('does not invent a revision when the node lacks an exact receipt', () => {
    const wrapper = card()
    expect(wrapper.text()).toContain('Installed revision unavailable')
    expect(wrapper.text()).not.toContain('1.0.0')
  })
})
