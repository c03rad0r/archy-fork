import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, describe, expect, it, vi } from 'vitest'
import Cloud from '../Cloud.vue'
import { useAppStore } from '@/stores/app'
import { fileBrowserClient } from '@/api/filebrowser-client'
import { rpcClient } from '@/api/rpc-client'

vi.mock('vue-router', () => ({
  useRoute: () => ({ name: 'cloud', path: '/dashboard/cloud', fullPath: '/dashboard/cloud?tab=mine', query: { tab: 'mine' } }),
  useRouter: () => ({ push: vi.fn(), afterEach: vi.fn() }),
  onBeforeRouteLeave: vi.fn(),
  onBeforeRouteUpdate: vi.fn(),
  RouterLink: { name: 'RouterLink', props: ['to'], template: '<a><slot /></a>' },
}))

vi.mock('@/api/rpc-client', () => ({
  rpcClient: { federationListNodes: vi.fn().mockResolvedValue({ nodes: [] }), call: vi.fn().mockResolvedValue({ items: [] }) },
}))

afterEach(() => vi.restoreAllMocks())

describe('Cloud My Files startup', () => {
  it('reloads an early empty My Files list when File Browser becomes running', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const app = useAppStore()
    app.data = { 'package-data': {} } as never
    vi.spyOn(fileBrowserClient, 'login').mockResolvedValue(true)
    vi.spyOn(fileBrowserClient, 'listDirectory').mockImplementation(async path => path === '/Photos'
      ? [{ name: 'paid.mp4', path: '/Photos/paid.mp4', extension: 'mp4', type: 'video/mp4', size: 42, modified: '', isDir: false }]
      : [])
    vi.mocked(rpcClient.call).mockResolvedValue({ items: [] } as never)

    const wrapper = mount(Cloud, { global: { plugins: [pinia] } })
    await flushPromises()
    expect(wrapper.text()).not.toContain('paid.mp4')

    app.data = { 'package-data': { filebrowser: { state: 'running' } } } as never
    await flushPromises()
    expect(wrapper.text()).toContain('paid.mp4')
    expect(fileBrowserClient.listDirectory).toHaveBeenCalledWith('/Photos')
    wrapper.unmount()
  })
})
