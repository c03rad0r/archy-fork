import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import AppLoginDetails from '../AppLoginDetails.vue'
import { fetchPackageCredentials } from '@/api/packageCredentials'
import { useAuthStore } from '@/stores/auth'
vi.mock('@/api/packageCredentials', () => ({ fetchPackageCredentials: vi.fn() }))
const fields = [{ label: 'Username', value: 'fixture-user' }, { label: 'Password', value: 'fixture-secret', sensitive: true }]
beforeEach(() => {
  setActivePinia(createPinia()); vi.clearAllMocks()
  vi.mocked(fetchPackageCredentials).mockResolvedValue({ credentials: fields })
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: vi.fn().mockResolvedValue(undefined) } })
})
describe('explicit app login details', () => {
  it('does not fetch on mount; explicit reveal keeps both copy fields available', async () => {
    const wrapper = mount(AppLoginDetails, { props: { appId: 'filebrowser' } })
    await flushPromises(); expect(fetchPackageCredentials).not.toHaveBeenCalled()
    await wrapper.get('button').trigger('click'); await flushPromises()
    expect(fetchPackageCredentials).toHaveBeenCalledTimes(1)
    await wrapper.get('[aria-label="Copy Username"]').trigger('click')
    await wrapper.get('[aria-label="Copy Password"]').trigger('click')
    expect(navigator.clipboard.writeText).toHaveBeenNthCalledWith(1, 'fixture-user')
    expect(navigator.clipboard.writeText).toHaveBeenNthCalledWith(2, 'fixture-secret')
    expect(wrapper.findAll('input')).toHaveLength(2)
    expect(fetchPackageCredentials).toHaveBeenCalledTimes(1)
    await wrapper.get('button').trigger('click'); expect(wrapper.findAll('input')).toHaveLength(0)
    wrapper.unmount()
  })
  it.each(['app change', 'logout', 'unmount'])('aborts an outstanding reveal on %s', async reason => {
    let resolve!: (value: { credentials: typeof fields }) => void
    vi.mocked(fetchPackageCredentials).mockImplementationOnce(() => new Promise(done => { resolve = done }))
    const wrapper = mount(AppLoginDetails, { props: { appId: 'filebrowser' } })
    await wrapper.get('button').trigger('click')
    const signal = vi.mocked(fetchPackageCredentials).mock.calls[0]![1]!.signal!
    if (reason === 'app change') await wrapper.setProps({ appId: 'gitea' })
    if (reason === 'logout') { useAuthStore().sessionClosed = true; await flushPromises() }
    if (reason === 'unmount') wrapper.unmount()
    expect(signal.aborted).toBe(true)
    resolve({ credentials: fields }); await flushPromises()
    if (reason !== 'unmount') { expect(wrapper.findAll('input')).toHaveLength(0); wrapper.unmount() }
  })
})
