// @vitest-environment-options {"url":"http://node.test:18480/dashboard/apps"}
import { __setSignedCatalogForTests } from '@/views/discover/curatedApps'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import AppLoginDetails from '../AppLoginDetails.vue'
import { fetchPackageCredentials } from '@/api/packageCredentials'
import { useAuthStore } from '@/stores/auth'
vi.mock('@/api/packageCredentials', () => ({ fetchPackageCredentials: vi.fn() }))
const fields = [{ label: 'Username', value: 'fixture-user' }, { label: 'Password', value: 'fixture-secret', sensitive: true }]
beforeEach(() => {
  setActivePinia(createPinia()); vi.clearAllMocks(); __setSignedCatalogForTests({ apps: {} })
  vi.mocked(fetchPackageCredentials).mockResolvedValue({ credentials: fields })
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: vi.fn().mockResolvedValue(undefined) } })
})
describe('explicit app login details', () => {
  it('keeps toolbar credentials closed until clicked and open while the app is used', async () => {
    const wrapper = mount(AppLoginDetails, { props: { appId: 'filebrowser', toolbar: true } })
    await flushPromises()
    expect(wrapper.text()).toBe('Login details')
    expect(fetchPackageCredentials).not.toHaveBeenCalled()
    await wrapper.get('button').trigger('click'); await flushPromises()
    window.dispatchEvent(new Event('blur'))
    expect(wrapper.findAll('input')).toHaveLength(2)
    expect(wrapper.get('[aria-live]').classes()).toContain('absolute')
    wrapper.unmount()
  })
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
  it.each(['gitea', 'archipelago-source', 'indeedhub', 'mempool', 'unknown-app', 'qortal'])('hides the iframe login control for %s without probing credentials', async appId => {
    const wrapper = mount(AppLoginDetails, { props: { appId, toolbar: true } })
    await flushPromises()
    expect(wrapper.find('section').exists()).toBe(false)
    expect(fetchPackageCredentials).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('offers a signed new app card without fetching secrets before explicit reveal', async () => {
    __setSignedCatalogForTests({ apps: { 'new-catalog-app': { version: '1', manifest: { app: {
      id: 'new-catalog-app', credentials: { prompt_before_launch: true, items: [{}] },
    } } } } })
    const wrapper = mount(AppLoginDetails, { props: { appId: 'new-catalog-app', toolbar: true } })
    await flushPromises()
    expect(wrapper.text()).toBe('Login details')
    expect(fetchPackageCredentials).not.toHaveBeenCalled()
    await wrapper.get('button').trigger('click'); await flushPromises()
    expect(wrapper.findAll('input')).toHaveLength(2)
    wrapper.unmount()
  })
  it('hands a refused preview launch to the same node’s dashboard without a credential in the URL', async () => {
    vi.mocked(fetchPackageCredentials).mockRejectedValueOnce(new Error('Native signing and Cloud registration from app origins require the dashboard consent bridge'))
    const wrapper = mount(AppLoginDetails, { props: { appId: 'filebrowser', initiallyOpen: true } })
    await flushPromises()
    expect(wrapper.get('[role="alert"] a').attributes('href')).toBe('http://node.test/dashboard/apps/filebrowser')
    expect(wrapper.text()).not.toContain('Cloud registration')
    expect(wrapper.text()).not.toContain('Try again')
    expect(wrapper.find('input').exists()).toBe(false)
    wrapper.unmount()
  })
  it('closes and clears credentials using the top-right close button', async () => {
    const wrapper = mount(AppLoginDetails, { props: { appId: 'datum', toolbar: true } })
    await wrapper.get('button').trigger('click'); await flushPromises()
    const close = wrapper.get('[aria-label="Close login details"]')
    expect(close.classes()).toEqual(expect.arrayContaining(['absolute', 'right-2', 'top-2']))
    await close.trigger('click')
    expect(wrapper.findAll('input')).toHaveLength(0)
    expect(wrapper.text()).toBe('Login details')
    expect(fetchPackageCredentials).toHaveBeenCalledTimes(1)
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
