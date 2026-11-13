import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import SourceLibraries from '../SourceLibraries.vue'
import { useCloudSourcesStore } from '@/stores/cloudSources'
import { cloudSources, type SourceIdentity, type SourceItem } from '@/api/cloud-sources'
import { sourceFile, sourceSharePath } from '@/api/source-files'
vi.mock('@/api/cloud-sources', () => ({ cloudSources: { list: vi.fn(), discover: vi.fn(), browse: vi.fn(), connect: vi.fn(), disconnect: vi.fn(), stream: vi.fn(), release: vi.fn() } }))
const a: SourceIdentity = { connection_id: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', kind: 'nextcloud', installation: 'synthetic-install', account_id: 'alice' }
const b: SourceIdentity = { ...a, kind: 'immich', connection_id: 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb', account_id: 'bob' }
const configured = (identity: SourceIdentity) => ({ connection_id: identity.connection_id, identity, error: null })
function item(source = a, name = 'same-name.jpg'): SourceItem { return { source, upstream_id: '42', locator: [name], name, mime_type: 'image/jpeg', size: 8, revision: 'revision', directory: false, preview: true, download: true } }
const modal = { props: ['show', 'title'], template: '<div v-if="show" role="dialog"><h2>{{ title }}</h2><slot /></div>' }
function render() { return mount(SourceLibraries, { global: { stubs: { BaseModal: modal } } }) }
function deferred<T>() { let resolve!: (value: T) => void; const promise = new Promise<T>(res => { resolve = res }); return { resolve, promise } }
beforeEach(() => {
  setActivePinia(createPinia()); vi.resetAllMocks()
  vi.mocked(cloudSources.list).mockResolvedValue({ sources: [configured(a), configured(b)] })
  vi.mocked(cloudSources.browse).mockImplementation(async id => ({ items: [item(id === a.connection_id ? a : b)], next_page: null }))
})
describe('connected apps and unified files', () => {
  it('shows only connection rows, with separate files indexed for each account', async () => {
    const wrapper = render(); await flushPromises()
    expect(wrapper.findAll('[data-connected-app]')).toHaveLength(2)
    expect(wrapper.find('select').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('same-name.jpg')
    const store = useCloudSourcesStore()
    expect(store.files).toHaveLength(2)
    expect(sourceFile(store.files[0]!).path).not.toBe(sourceFile(store.files[1]!).path)
    expect(sourceSharePath(item(a))).not.toBe(sourceSharePath(item(b)))
    expect(sourceSharePath(item(a))).not.toBe(sourceSharePath({ ...item(a), revision: 'changed' }))
    wrapper.unmount()
  })
  it('indexes nested folders and every page without a FileBrowser session', async () => {
    vi.mocked(cloudSources.list).mockResolvedValue({ sources: [configured(a)] })
    vi.mocked(cloudSources.browse).mockImplementation(async (_id, folder, page) => ({
      items: folder.length ? [{ ...item(a, 'nested.jpg'), upstream_id: 'nested' }] : page === 1 ? [{ ...item(a, 'Documents'), directory: true, locator: ['Documents'] }] : [item()],
      next_page: !folder.length && page === 1 ? 2 : null, listing_revision: 'stable',
    }))
    const store = useCloudSourcesStore(); await store.refresh()
    expect(store.files.map(file => file.name).sort()).toEqual(['nested.jpg', 'same-name.jpg'])
    expect(cloudSources.browse).toHaveBeenCalledWith(a.connection_id, [], 2, expect.any(AbortSignal), 'stable')
  })
  it('opens a connected folder before the background file index finishes', async () => {
    const late = deferred<{ items: SourceItem[]; next_page: null }>()
    vi.mocked(cloudSources.browse).mockReturnValue(late.promise)
    const store = useCloudSourcesStore()
    await store.ensureLoaded()
    expect(store.sources).toHaveLength(2); expect(store.indexing).toBe(true)
    late.resolve({ items: [item()], next_page: null }); await flushPromises()
    expect(store.indexing).toBe(false)
  })
  it('keeps other sources usable when one source fails', async () => {
    vi.mocked(cloudSources.browse).mockImplementation(async id => { if (id === a.connection_id) throw new Error('App unavailable'); return { items: [item(b)], next_page: null } })
    const store = useCloudSourcesStore(); await store.refresh()
    expect(store.errors[a.connection_id]).toBe('App unavailable')
    expect(store.files.map(file => file.source.connection_id)).toEqual([b.connection_id])
  })
  it('shows a saved connection health issue and keeps reconnect open for advanced setup', async () => {
    const issue = { kind: 'immich' as const, connection_id: b.connection_id, message: 'Could not verify the saved app connection. Try again; if this persists, use advanced setup to reconnect the same account. Your saved connection and files are preserved.' }
    const other = { ...b, connection_id: 'cccccccc-cccc-4ccc-8ccc-cccccccccccc' }
    vi.mocked(cloudSources.list).mockResolvedValue({ sources: [configured(b), configured(other)], setup_issues: [issue] })
    vi.mocked(cloudSources.discover).mockResolvedValue({ sources: [configured(b), configured(other)], setup_issues: [issue] })
    const wrapper = render(); await flushPromises()
    expect(wrapper.findAll('[data-connected-app]')[0]!.text()).toContain('Could not verify')
    expect(wrapper.findAll('[data-connected-app]')[0]!.find('.text-red-400').text()).toContain('Could not verify')
    expect(wrapper.findAll('[data-connected-app]')[1]!.text()).toContain('Connected')
    await wrapper.findAll('button').find(button => button.text() === 'Connect an app')!.trigger('click')
    await wrapper.get('[aria-label="App"]').setValue('immich')
    await wrapper.get('form').trigger('submit'); await flushPromises()
    expect(cloudSources.discover).toHaveBeenCalledWith('immich', expect.any(AbortSignal))
    expect(wrapper.get('[role="dialog"]').text()).toContain('Could not verify')
    expect(cloudSources.connect).not.toHaveBeenCalled()
    wrapper.unmount()
  })
  it('discards late results after disconnect and reset', async () => {
    const late = deferred<{ items: SourceItem[]; next_page: null }>()
    vi.mocked(cloudSources.browse).mockReturnValue(late.promise)
    const store = useCloudSourcesStore(); const pending = store.refresh(); await flushPromises()
    store.register([item(a)]); store.remove(a.connection_id); store.reset()
    late.resolve({ items: [item(a)], next_page: null }); await pending
    expect(store.files).toEqual([]); expect(store.sources).toEqual([])
    expect(store.lookup(sourceFile(item(a)).path)).toBeUndefined()
  })
  it('removes files and browsed entries when disconnected elsewhere', async () => {
    const store = useCloudSourcesStore(); await store.refresh(); store.register([item(a)])
    vi.mocked(cloudSources.list).mockResolvedValue({ sources: [configured(b)] }); await store.refresh()
    expect(store.files).toHaveLength(1); expect(store.lookup(sourceFile(item(a)).path)).toBeUndefined()
  })
  it('keeps a failed disconnect visible and removes it only after success', async () => {
    const wrapper = render(); await flushPromises()
    await wrapper.get('[aria-label="Disconnect Immich"]').trigger('click')
    vi.mocked(cloudSources.disconnect).mockRejectedValueOnce(new Error('Offline'))
    const confirm = () => wrapper.findAll('[role="dialog"] button').find(button => button.text() === 'Disconnect')!
    await confirm().trigger('click'); await flushPromises()
    expect(wrapper.text()).toContain('Offline'); expect(wrapper.findAll('[data-connected-app]')).toHaveLength(2)
    vi.mocked(cloudSources.disconnect).mockResolvedValue({}); vi.mocked(cloudSources.list).mockResolvedValue({ sources: [configured(a)] })
    await confirm().trigger('click'); await flushPromises()
    expect(wrapper.findAll('[data-connected-app]')).toHaveLength(1)
    expect(useCloudSourcesStore().files.every(file => file.source.connection_id === a.connection_id)).toBe(true)
    wrapper.unmount()
  })
  it('clears credentials when setup is cancelled and ignores a late reply', async () => {
    const wrapper = render(); await flushPromises()
    const open = () => wrapper.findAll('button').find(button => button.text() === 'Connect an app')!.trigger('click')
    await open(); await wrapper.findAll('button').find(button => button.text() === 'Advanced setup: choose another account')!.trigger('click'); await wrapper.get('[aria-label="Nextcloud login"]').setValue('alice'); await wrapper.get('[aria-label="Nextcloud app password"]').setValue('test-password')
    const late = deferred<{ source: SourceIdentity }>(); vi.mocked(cloudSources.connect).mockReturnValue(late.promise)
    await wrapper.get('form').trigger('submit'); await wrapper.findAll('button').find(button => button.text() === 'Cancel')!.trigger('click')
    expect(vi.mocked(cloudSources.connect).mock.calls[0]![1]!.aborted).toBe(true)
    late.resolve({ source: a }); await flushPromises(); await open(); await wrapper.findAll('button').find(button => button.text() === 'Advanced setup: choose another account')!.trigger('click')
    expect((wrapper.get('[aria-label="Nextcloud app password"]').element as HTMLInputElement).value).toBe('')
    expect(cloudSources.list).toHaveBeenCalledTimes(1); wrapper.unmount()
  })
})
