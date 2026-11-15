import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import OsUpdateStatus from '../OsUpdateStatus.vue'

describe('OS update status', () => {
  const installed = {
    version: 1, supported: true, phase: 'REBOOT_REQUIRED', installed_os: 'Debian 13', installed_kernel: '6.12-new',
    running_kernel: '6.12-old', reboot_required: true, post_boot_verified: false,
  }

  it('distinguishes installed packages from the running kernel without a reboot action', () => {
    const wrapper = mount(OsUpdateStatus, { props: { status: installed } })
    expect(wrapper.text()).toContain('Packages installed — reboot required')
    expect(wrapper.text()).toContain('6.12-old')
    expect(wrapper.text()).toContain('Not verified')
    expect(wrapper.text()).toContain('separately approved power operation')
    expect(wrapper.findAll('button')).toHaveLength(0)
  })

  it('drops a prior verified observation when fresh status is missing', async () => {
    const wrapper = mount(OsUpdateStatus, { props: { status: {
      ...installed, phase: 'POSTBOOT_CONFIRMED', running_kernel: '6.12-new', reboot_required: false, post_boot_verified: true,
    } } })
    expect(wrapper.text()).toContain('OS update verified after boot')
    await wrapper.setProps({ status: undefined })
    expect(wrapper.text()).toContain('OS update status unavailable')
    expect(wrapper.text()).not.toContain('6.12-old')
  })

  it.each(['UNKNOWN', 'RECONCILIATION_REQUIRED'])('keeps %s actionable without promising OS rollback', (phase) => {
    const wrapper = mount(OsUpdateStatus, { props: { status: { ...installed, phase } } })
    expect(wrapper.text()).toContain('Packages may be partially installed')
    expect(wrapper.text()).toContain('application rollback does not roll back Debian packages')
    expect(wrapper.text()).toContain('Not verified')
  })

  it('rejects contradictory post-boot success and generic COMPLETE', () => {
    for (const phase of ['POSTBOOT_CONFIRMED', 'COMPLETE']) {
      const wrapper = mount(OsUpdateStatus, { props: { status: { ...installed, phase, post_boot_verified: true } } })
      expect(wrapper.text()).toContain('OS update status unavailable')
    }
  })

  it('explains legacy capability refusal', () => {
    const wrapper = mount(OsUpdateStatus, { props: { status: { ...installed, supported: false, phase: 'UNSUPPORTED' } } })
    expect(wrapper.text()).toContain('provision the supported protected OS updater')
  })

  it('does not label a downloaded target kernel as installed or boot-verified', () => {
    const wrapper = mount(OsUpdateStatus, { props: { status: {
      ...installed, phase: 'VERIFIED', installed_kernel: null, reboot_required: null,
    } } })
    expect(wrapper.text()).toContain('OS packages verified for installation')
    expect(wrapper.text()).toContain('Installed target kernelUnknown')
    expect(wrapper.text()).toContain('Running kernel6.12-old')
    expect(wrapper.text()).toContain('Reboot requiredUnknown')
    expect(wrapper.text()).toContain('Post-boot verificationNot verified')
    expect(wrapper.text()).not.toContain('Packages installed')
  })

  it('keeps known protocol evidence failure distinct from a legacy updater', () => {
    const wrapper = mount(OsUpdateStatus, { props: { status: {
      ...installed, supported: false, phase: 'UNKNOWN', installed_os: null, installed_kernel: null,
      running_kernel: null, reboot_required: null,
    } } })
    expect(wrapper.text()).toContain('OS update outcome unknown')
    expect(wrapper.text()).toContain('retained package journal')
    expect(wrapper.text()).not.toContain('OS updater upgrade required')
  })
  it('shows current host facts without inventing OS transaction verification', () => {
    const wrapper = mount(OsUpdateStatus, { props: { showHostInfo: true, host: {
      available: true, os: 'Debian GNU/Linux 13', running_kernel: '6.12-current', cached_package_updates: 0,
    } } })
    expect(wrapper.text()).toContain('Debian GNU/Linux 13')
    expect(wrapper.text()).toContain('6.12-current')
    expect(wrapper.text()).toContain('Not verified')
    expect(wrapper.text()).toContain('OS update status unavailable')
    expect(wrapper.text()).toContain('does not download new lists')
  })

  it('requests a read-only refresh and distinguishes unavailable counts from zero', async () => {
    const wrapper = mount(OsUpdateStatus, { props: { showHostInfo: true, host: { available: false } } })
    expect(wrapper.text()).toContain('Available Debian package updates (cached): Unknown')
    await wrapper.get('button').trigger('click')
    expect(wrapper.emitted('refresh')).toHaveLength(1)
    await wrapper.setProps({ checking: true })
    expect(wrapper.get('button').attributes('disabled')).toBeDefined()
  })

})
