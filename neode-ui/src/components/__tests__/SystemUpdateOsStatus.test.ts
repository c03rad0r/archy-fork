import { flushPromises, shallowMount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import SystemUpdate from '@/views/SystemUpdate.vue'

const mocks = vi.hoisted(() => ({
  call: vi.fn(), connection: undefined as undefined | ((state: string) => void),
}))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: mocks.call } }))
vi.mock('@/api/websocket', () => ({ wsClient: { onConnectionStateChange: (callback: (state: string) => void) => {
  mocks.connection = callback
  return () => { mocks.connection = undefined }
} } }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))

describe('System Update OS status polling', () => {
  let status: Record<string, unknown>
  let offer: Record<string, unknown> | null
  beforeEach(() => {
    vi.useFakeTimers()
    offer = null
    status = {
      current_version: '2.0.1-alpha', last_check: null, update_available: false,
      update_in_progress: false, rollback_available: false, manifest_mirror: null,
      terminal_workspace: { schema_version: 1, state: 'NO_D09_TRANSACTION', reason: 'NONE' },
      os_update: { version: 1, supported: true, phase: 'REBOOT_REQUIRED',
        installed_os: 'Debian trixie', installed_kernel: 'new-kernel', running_kernel: 'old-kernel',
        reboot_required: true, post_boot_verified: false },
    }
    mocks.call.mockReset().mockImplementation(async ({ method }: { method: string }) => {
      if (method === 'update.status') return status
      if (method === 'update.check') return { current_version: '2.0.1-alpha', update_available: !!offer, update: offer }
      if (method === 'update.list-mirrors') return { mirrors: [] }
      if (method === 'update.get-schedule') return { schedule: 'manual' }
      if (method === 'update.get-source') return { source: 'origin', provide_dht: false, swarm_available: false, swarm_enabled: false }
      throw new Error(`Unexpected mutation: ${method}`)
    })
  })
  afterEach(() => { vi.useRealTimers() })

  it('offers download until staging matches the release on screen', async () => {
    offer = { version: '2.1.28', release_identity: 'b'.repeat(64), changelog: [], components: 2 }
    status.update_in_progress = true
    status.staged_release_identity = 'a'.repeat(64)
    const wrapper = shallowMount(SystemUpdate, { global: {
      mocks: { $ver: (v: string) => v }, stubs: { Teleport: true },
    } })
    await flushPromises()
    expect(wrapper.text()).toContain('systemUpdate.downloadUpdate')
    expect(wrapper.text()).not.toContain('systemUpdate.applyUpdate')
    status.staged_release_identity = offer.release_identity
    await vi.advanceTimersByTimeAsync(10000)
    expect(wrapper.text()).toContain('systemUpdate.applyUpdate')
    mocks.connection?.('disconnected')
    await flushPromises()
    expect(wrapper.text()).not.toContain('systemUpdate.applyUpdate')
    wrapper.unmount()
  })

  it('shows the classic install screen for an acknowledged OTA and leaves it on recovery', async () => {
    const identity = 'b'.repeat(64)
    offer = { version: '2.1.28', release_identity: identity, changelog: [], components: 2 }
    sessionStorage.setItem('archy.application-update-attempt.v1', JSON.stringify({
      identity, version: '2.1.28', id: null, previous: null, deadline: Date.now() + 60000,
    }))
    const wrapper = shallowMount(SystemUpdate, { global: {
      mocks: { $ver: (v: string) => v }, stubs: { Teleport: true },
    } })
    await flushPromises()
    expect(wrapper.find('.install-overlay-ascii').exists()).toBe(false)
    const transaction = { id: 'fixture', release_identity: identity, version: '2.1.28', phase: 'installing' }
    status.application_transaction = transaction
    await vi.advanceTimersByTimeAsync(2000)
    expect(wrapper.find('.install-overlay-ascii').exists()).toBe(true)
    expect(wrapper.text()).toContain('systemUpdate.overlayApplying')
    status.application_transaction = { ...transaction, phase: 'aborted' }
    await vi.advanceTimersByTimeAsync(2000)
    expect(wrapper.find('.install-overlay-ascii').exists()).toBe(false)
    expect(wrapper.text()).toContain('entered recovery')
    wrapper.unmount()
  })

  it('keeps a resumed transfer visible across a failed status poll', async () => {
    status.download_progress = { bytes_downloaded: 25, total_bytes: 100, active: true }
    const wrapper = shallowMount(SystemUpdate, { global: {
      mocks: { $ver: (v: string) => v }, stubs: { Teleport: true },
    } })
    await flushPromises()
    expect(wrapper.get('[role="progressbar"]').attributes('aria-valuenow')).toBe('25')
    mocks.call.mockRejectedValueOnce(new Error('status unavailable'))
    await vi.advanceTimersByTimeAsync(1000)
    expect(wrapper.find('[role="progressbar"]').exists()).toBe(true)
    status.download_progress = { bytes_downloaded: 100, total_bytes: 100, active: false }
    await vi.advanceTimersByTimeAsync(1000)
    expect(wrapper.find('[role="progressbar"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('renders RPC evidence, clears it on disconnect, and refuses stale postboot success', async () => {
    const wrapper = shallowMount(SystemUpdate, { global: {
      mocks: { $ver: (v: string) => v },
      stubs: { OsUpdateStatus: false, Teleport: true },
    } })
    await flushPromises()
    expect(wrapper.get('[data-testid="os-update-status"]').text()).toContain('Packages installed — reboot required')
    expect(wrapper.text()).toContain('No newer application release offered')
    mocks.connection?.('disconnected')
    await flushPromises()
    expect(wrapper.get('[data-testid="os-update-status"]').text()).toContain('OS update status unavailable')
    status.os_update = { ...(status.os_update as object), phase: 'POSTBOOT_CONFIRMED', post_boot_verified: true }
    mocks.connection?.('connected')
    await flushPromises()
    expect(wrapper.get('[data-testid="os-update-status"]').text()).toContain('OS update status unavailable')
    expect(mocks.call.mock.calls.every(([request]) => !/reboot|shutdown|apply|rollback/.test(request.method))).toBe(true)
    wrapper.unmount()
  })

  it.each(['pending', 'applying', 'blocked', 'reconciliation-required', 'complete'])('shows runtime prerequisite phase %s without package mutations', async phase => {
    status.runtime_prerequisites = { required: true, phase }
    status.update_in_progress = phase !== 'complete'
    const wrapper = shallowMount(SystemUpdate, { global: {
      mocks: { $ver: (v: string) => v }, stubs: { Teleport: true },
    } })
    await flushPromises()
    const text = wrapper.get('[data-testid="runtime-prerequisites"]').text()
    expect(text).toContain(phase === 'reconciliation-required' ? 'installation was interrupted' : phase === 'applying' ? 'Installing required system packages' : phase === 'complete' ? 'Required system packages installed' : phase === 'blocked' ? 'could not be verified' : phase)
    expect(text).toContain('rollback does not undo Debian package changes')
    mocks.connection?.('disconnected')
    await flushPromises()
    expect(wrapper.get('[data-testid="runtime-prerequisites"]').text()).toContain('unknown')
    expect(mocks.call.mock.calls.every(([request]) => !/apply|rollback/.test(request.method))).toBe(true)
    wrapper.unmount()
  })

  it('shows the actionable legacy refusal from the apply handler', async () => {
    const wrapper = shallowMount(SystemUpdate, { global: {
      mocks: { $ver: (v: string) => v }, stubs: { OsUpdateStatus: false, Teleport: true },
    } })
    await flushPromises()
    mocks.call.mockRejectedValueOnce(new Error('OS updater upgrade required: provision the supported protected updater first'))
    await (wrapper.vm as unknown as { applyUpdate: () => Promise<void> }).applyUpdate()
    await flushPromises()
    expect(wrapper.text()).toContain('OS updater upgrade required: provision the supported protected updater first')
    wrapper.unmount()
  })
})
