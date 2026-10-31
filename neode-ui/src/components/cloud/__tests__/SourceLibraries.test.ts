import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import SourceLibraries from '../SourceLibraries.vue'
import { cloudSources, type SourceIdentity, type SourceItem } from '@/api/cloud-sources'
vi.mock('@/api/cloud-sources', () => ({ cloudSources: { list: vi.fn(), browse: vi.fn(), connect: vi.fn(), disconnect: vi.fn(), stream: vi.fn(), release: vi.fn() } }))
const a: SourceIdentity = { connection_id: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', kind: 'nextcloud', installation: 'synthetic-install', account_id: 'alice' }
const b: SourceIdentity = { ...a, connection_id: 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb', account_id: 'bob' }
function item(source = a): SourceItem { return { source, upstream_id: '42', locator: ['same-name.jpg'], name: 'same-name.jpg', mime_type: 'image/jpeg', size: 8, revision: 'revision', directory: false, preview: true, download: true } }
const modal = { name: 'BaseModal', props: ['show', 'title'], template: '<div v-if="show" role="dialog"><h2>{{ title }}</h2><slot /></div>' }
function render() { return mount(SourceLibraries, { global: { stubs: { BaseModal: modal } } }) }
function deferred<T>() { let resolve!: (value: T) => void; const promise = new Promise<T>(res => { resolve = res }); return { resolve, promise } }
beforeEach(() => {
  vi.resetAllMocks()
  vi.mocked(cloudSources.list).mockResolvedValue({ sources: [{ connection_id: a.connection_id, identity: a, error: null }, { connection_id: b.connection_id, identity: b, error: null }] })
  vi.mocked(cloudSources.browse).mockResolvedValue({ items: [item()], next_page: null })
  vi.mocked(cloudSources.stream).mockResolvedValue('/api/blob/cloud-source/cccccccc-cccc-4ccc-8ccc-cccccccccccc')
  vi.mocked(cloudSources.release).mockResolvedValue({})
})
describe('independent account libraries', () => {
  const album = { id: 'eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee', name: 'Private holiday' }
  function immichInventory() {
    const identity: SourceIdentity = { ...a, kind: 'immich' }
    vi.mocked(cloudSources.list).mockResolvedValue({ sources: [
      { connection_id: a.connection_id, identity, error: null },
      { connection_id: b.connection_id, identity: b, error: null },
    ] })
    return identity
  }
  it('selects an authorized Immich album, resets pagination and closes private previews', async () => {
    const identity = immichInventory()
    vi.mocked(cloudSources.browse).mockResolvedValue({ items: [item(identity)], albums: [album], next_page: 2 })
    const wrapper = render(); await flushPromises()
    await wrapper.findAll('button').find(button => button.text() === 'Next')!.trigger('click'); await flushPromises()
    expect(wrapper.text()).toContain('Page 2')
    await wrapper.get('button[aria-label="Preview same-name.jpg"]').trigger('click'); await flushPromises()
    await wrapper.get('select[aria-label="Immich album"]').setValue(album.id); await flushPromises()
    expect(cloudSources.browse).toHaveBeenLastCalledWith(a.connection_id, [], 1, expect.any(AbortSignal), undefined, album.id)
    expect(wrapper.text()).toContain('Page 1')
    expect(wrapper.find('[role="dialog"]').exists()).toBe(false)
    expect(cloudSources.release).toHaveBeenCalled()
    wrapper.unmount()
  })
  it('keeps asset-only Immich keys usable without offering unauthorized albums', async () => {
    const identity = immichInventory()
    vi.mocked(cloudSources.browse).mockResolvedValue({ items: [item(identity)], albums: null, next_page: null })
    const wrapper = render(); await flushPromises()
    expect(wrapper.text()).toContain('same-name.jpg')
    expect(wrapper.find('select[aria-label="Immich album"]').exists()).toBe(false)
    wrapper.unmount()
  })
  it('discards late album results and selection after switching accounts', async () => {
    const identity = immichInventory()
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [item(identity)], albums: [album], next_page: null })
    const wrapper = render(); await flushPromises()
    const late = deferred<{ items: SourceItem[]; albums: Array<typeof album>; next_page: null }>()
    vi.mocked(cloudSources.browse).mockReturnValueOnce(late.promise).mockResolvedValueOnce({ items: [{ ...item(b), name: 'Bob only' }], next_page: null })
    await wrapper.get('select[aria-label="Immich album"]').setValue(album.id); await flushPromises()
    const calls = vi.mocked(cloudSources.browse).mock.calls
    const signal = calls[calls.length - 1]![3]!
    await wrapper.get('select[aria-label="Library"]').setValue(b.connection_id); await flushPromises()
    late.resolve({ items: [{ ...item(identity), name: 'Late private album' }], albums: [album], next_page: null }); await flushPromises()
    expect(signal.aborted).toBe(true)
    expect(wrapper.text()).toContain('Bob only')
    expect(wrapper.text()).not.toContain('Late private album')
    expect(wrapper.find('select[aria-label="Immich album"]').exists()).toBe(false)
    expect(cloudSources.browse).toHaveBeenLastCalledWith(b.connection_id, [], 1, expect.any(AbortSignal))
    wrapper.unmount()
  })
  it('does not silently show all assets when a selected album becomes unavailable', async () => {
    const identity = immichInventory()
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [item(identity)], albums: [album], next_page: null })
    const wrapper = render(); await flushPromises()
    vi.mocked(cloudSources.browse).mockRejectedValueOnce(new Error('Album is unavailable'))
    await wrapper.get('select[aria-label="Immich album"]').setValue(album.id); await flushPromises()
    expect(wrapper.text()).toContain('Album is unavailable')
    expect(wrapper.text()).not.toContain('same-name.jpg')
    expect(wrapper.get('select[aria-label="Immich album"]').element).toHaveProperty('value', album.id)
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [item(identity)], albums: [], next_page: null })
    await wrapper.get('select[aria-label="Immich album"]').setValue(''); await flushPromises()
    expect(cloudSources.browse).toHaveBeenLastCalledWith(a.connection_id, [], 1, expect.any(AbortSignal))
    expect(wrapper.text()).toContain('same-name.jpg')
    wrapper.unmount()
  })
  it('filters loaded files by verified media categories while keeping folders navigable', async () => {
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [
      { ...item(), upstream_id: 'folder', name: 'Nested', directory: true, locator: ['Nested'] },
      { ...item(), upstream_id: 'video', name: 'Derived video', mime_type: 'application/octet-stream', preview_kind: 'video' },
      { ...item(), upstream_id: 'audio', name: 'Sound', mime_type: 'audio/ogg; codecs=opus' },
      { ...item(), upstream_id: 'doc', name: 'Not really a photo.jpg', mime_type: 'application/pdf' },
    ], next_page: null })
    const wrapper = mount(SourceLibraries, { props: { category: 'photos' }, global: { stubs: { BaseModal: modal } } })
    await flushPromises()
    expect(wrapper.text()).toContain('Derived video'); expect(wrapper.text()).toContain('Nested')
    expect(wrapper.text()).not.toContain('Sound'); expect(wrapper.text()).not.toContain('Not really a photo.jpg')
    await wrapper.setProps({ category: 'music' })
    expect(wrapper.text()).toContain('Sound'); expect(wrapper.text()).toContain('Nested')
    expect(wrapper.text()).not.toContain('Derived video')
    await wrapper.setProps({ category: 'documents' })
    expect(wrapper.text()).toContain('Not really a photo.jpg'); expect(wrapper.text()).not.toContain('Sound')
    await wrapper.setProps({ category: 'all', search: 'missing' })
    expect(wrapper.text()).toContain('No loaded files match your filters.')
    expect(wrapper.text()).toContain('loaded on this page')
    wrapper.unmount()
  })
  it('browses without File Browser and isolates an unavailable account from another account', async () => {
    const wrapper = render(); await flushPromises()
    expect(wrapper.text()).toContain('same-name.jpg')
    expect(wrapper.text()).not.toContain('Share with peers')
    expect(wrapper.text()).not.toContain('Delete file')
    vi.mocked(cloudSources.browse).mockRejectedValueOnce(new Error('This account is unavailable'))
    await wrapper.get('select[aria-label="Library"]').setValue(b.connection_id); await flushPromises()
    expect(wrapper.text()).toContain('Other libraries remain available')
    await wrapper.get('select[aria-label="Library"]').setValue(a.connection_id); await flushPromises()
    expect(wrapper.text()).toContain('same-name.jpg')
    expect(cloudSources.browse).toHaveBeenLastCalledWith(a.connection_id, [], 1, expect.any(AbortSignal))
    wrapper.unmount()
  })
  it('ignores a late previous-account response after switching accounts', async () => {
    const old = deferred<{ items: SourceItem[]; next_page: null }>()
    vi.mocked(cloudSources.browse).mockReturnValueOnce(old.promise).mockResolvedValueOnce({ items: [{ ...item(b), name: 'Bob file' }], next_page: null })
    const wrapper = render(); await flushPromises()
    await wrapper.get('select[aria-label="Library"]').setValue(b.connection_id); await flushPromises()
    old.resolve({ items: [{ ...item(a), name: 'Alice late file' }], next_page: null }); await flushPromises()
    expect(wrapper.text()).toContain('Bob file'); expect(wrapper.text()).not.toContain('Alice late file')
    wrapper.unmount()
  })
  it('navigates account-relative folder breadcrumbs and releases a preview when closed', async () => {
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [{ ...item(), upstream_id: '7', name: 'Photos', directory: true, locator: ['Photos'] }], next_page: null })
    const wrapper = render(); await flushPromises()
    await wrapper.findAll('button').find(button => button.text() === 'Photos')!.trigger('click'); await flushPromises()
    expect(cloudSources.browse).toHaveBeenLastCalledWith(a.connection_id, ['Photos'], 1, expect.any(AbortSignal))
    await wrapper.get('button[aria-label="Preview same-name.jpg"]').trigger('click'); await flushPromises()
    expect(cloudSources.stream).toHaveBeenCalledWith(item(), false, expect.any(AbortSignal))
    const preview = wrapper.findAllComponents({ name: 'BaseModal' }).find(component => component.props('title') === 'same-name.jpg')!
    preview.vm.$emit('close'); await flushPromises()
    expect(cloudSources.release).toHaveBeenCalledWith('/api/blob/cloud-source/cccccccc-cccc-4ccc-8ccc-cccccccccccc')
    wrapper.unmount()
  })
  it('derives the account through setup without asking for its ID and clears the private key', async () => {
    vi.mocked(cloudSources.list).mockResolvedValueOnce({ sources: [] })
    vi.mocked(cloudSources.connect).mockResolvedValue({ source: { ...a, kind: 'immich' } })
    const wrapper = render(); await flushPromises()
    await wrapper.findAll('button').find(button => button.text() === 'Connect a library')!.trigger('click')
    await wrapper.get('select[aria-label="App"]').setValue('immich')
    await wrapper.get('input[aria-label="Immich API key"]').setValue('synthetic-private-key')
    expect(wrapper.get('input[aria-label="Immich API key"]').attributes('type')).toBe('password')
    await wrapper.get('form').trigger('submit'); await flushPromises()
    expect(cloudSources.connect).toHaveBeenCalledWith({ kind: 'immich', key: 'synthetic-private-key' }, expect.any(AbortSignal))
    await wrapper.findAll('button').find(button => button.text() === 'Connect a library')!.trigger('click')
    expect(wrapper.get('input[aria-label="Immich API key"]').element).toHaveProperty('value', '')
    expect(wrapper.text()).not.toContain('synthetic-private-key')
    wrapper.unmount()
  })
  it('cancels private setup without letting a late response switch the selected account', async () => {
    const pending = deferred<{ source: SourceIdentity }>()
    vi.mocked(cloudSources.connect).mockReturnValueOnce(pending.promise)
    const wrapper = render(); await flushPromises()
    await wrapper.findAll('button').find(button => button.text() === 'Connect a library')!.trigger('click'); await flushPromises()
    await wrapper.get('input[aria-label="Nextcloud login"]').setValue('alice')
    await wrapper.get('input[aria-label="Nextcloud app password"]').setValue('private-test-password')
    await wrapper.get('form').trigger('submit'); await flushPromises()
    const signal = vi.mocked(cloudSources.connect).mock.calls[0]![1]!
    await wrapper.get('[role="dialog"]').findAll('button').find(button => button.text() === 'Cancel')!.trigger('click')
    expect(signal.aborted).toBe(true)
    pending.resolve({ source: b }); await flushPromises()
    expect(wrapper.get('select[aria-label="Library"]').element).toHaveProperty('value', a.connection_id)
    expect(wrapper.find('[role="dialog"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('private-test-password')
    wrapper.unmount()
  })
  it('starts a download with the server-scoped item and never creates a public share', async () => {
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    const wrapper = render(); await flushPromises()
    await wrapper.get('button[aria-label="Download same-name.jpg"]').trigger('click'); await flushPromises()
    expect(cloudSources.stream).toHaveBeenCalledWith(item(), true, expect.any(AbortSignal))
    expect(click).toHaveBeenCalledTimes(1)
    wrapper.unmount(); click.mockRestore()
  })
  it('does not download a late previous-library response after switching accounts', async () => {
    const pending = deferred<string>()
    vi.mocked(cloudSources.stream).mockReturnValueOnce(pending.promise)
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    const wrapper = render(); await flushPromises()
    try {
      await wrapper.get('button[aria-label="Download same-name.jpg"]').trigger('click'); await flushPromises()
      const signal = vi.mocked(cloudSources.stream).mock.calls[0]![2]!
      await wrapper.get('select[aria-label="Library"]').setValue(b.connection_id); await flushPromises()
      const url = '/api/blob/cloud-source/cccccccc-cccc-4ccc-8ccc-cccccccccccc'
      pending.resolve(url); await flushPromises()
      expect(click).not.toHaveBeenCalled()
      expect(signal.aborted).toBe(true)
      expect(cloudSources.release).toHaveBeenCalledWith(url)
    } finally { wrapper.unmount(); click.mockRestore() }
  })
  it.each(['refresh', 'disconnect', 'unmount'])('cancels pending downloads on %s and releases late handles', async (action) => {
    const pending = deferred<string>()
    vi.mocked(cloudSources.stream).mockReturnValueOnce(pending.promise)
    vi.mocked(cloudSources.disconnect).mockResolvedValue({ disconnected: true })
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    const wrapper = render(); await flushPromises()
    let unmounted = false
    try {
      await wrapper.get('button[aria-label="Download same-name.jpg"]').trigger('click'); await flushPromises()
      const signal = vi.mocked(cloudSources.stream).mock.calls[0]![2]!
      if (action === 'unmount') { wrapper.unmount(); unmounted = true }
      else if (action === 'refresh') await wrapper.findAll('button').find(button => button.text() === 'Refresh')!.trigger('click')
      else {
        await wrapper.findAll('button').find(button => button.text() === 'Disconnect')!.trigger('click')
        await wrapper.get('[role="dialog"]').findAll('button').find(button => button.text() === 'Disconnect')!.trigger('click')
      }
      await flushPromises()
      const url = '/api/blob/cloud-source/cccccccc-cccc-4ccc-8ccc-cccccccccccc'
      pending.resolve(url); await flushPromises()
      expect(signal.aborted).toBe(true)
      expect(click).not.toHaveBeenCalled()
      expect(cloudSources.release).toHaveBeenCalledWith(url)
    } finally { if (!unmounted) wrapper.unmount(); click.mockRestore() }
  })
  it('a late cancelled download cannot clear a new download in the selected library', async () => {
    const old = deferred<string>(), fresh = deferred<string>()
    vi.mocked(cloudSources.stream).mockReturnValueOnce(old.promise).mockReturnValueOnce(fresh.promise)
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    const wrapper = render(); await flushPromises()
    try {
      await wrapper.get('button[aria-label="Download same-name.jpg"]').trigger('click'); await flushPromises()
      await wrapper.get('select[aria-label="Library"]').setValue(b.connection_id); await flushPromises()
      await wrapper.get('button[aria-label="Download same-name.jpg"]').trigger('click'); await flushPromises()
      old.resolve('/api/blob/cloud-source/old'); await flushPromises()
      expect(wrapper.get('button[aria-label="Download same-name.jpg"]').attributes('disabled')).toBeDefined()
      expect(click).not.toHaveBeenCalled()
      fresh.resolve('/api/blob/cloud-source/new'); await flushPromises()
      expect(click).toHaveBeenCalledTimes(1)
      expect(wrapper.get('button[aria-label="Download same-name.jpg"]').attributes('disabled')).toBeUndefined()
    } finally { wrapper.unmount(); click.mockRestore() }
  })
  it('aborts in-flight listing work when leaving the view', async () => {
    const pending = deferred<{ items: SourceItem[]; next_page: null }>()
    vi.mocked(cloudSources.browse).mockReturnValueOnce(pending.promise)
    const wrapper = render(); await flushPromises()
    const signal = vi.mocked(cloudSources.browse).mock.calls[0]![3]!
    wrapper.unmount(); expect(signal.aborted).toBe(true)
    pending.resolve({ items: [], next_page: null }); await flushPromises()
  })
  it('paginates Nextcloud with the same revision and replaces the visible page', async () => {
    const revision = 'a'.repeat(64)
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [{ ...item(), name: 'First page' }], next_page: 2, listing_revision: revision })
      .mockResolvedValueOnce({ items: [{ ...item(), upstream_id: '43', name: 'Second page' }], next_page: null, listing_revision: revision })
      .mockResolvedValueOnce({ items: [{ ...item(), name: 'First page' }], next_page: 2, listing_revision: revision })
    const wrapper = render(); await flushPromises()
    await wrapper.findAll('button').find(button => button.text() === 'Next')!.trigger('click'); await flushPromises()
    expect(cloudSources.browse).toHaveBeenLastCalledWith(a.connection_id, [], 2, expect.any(AbortSignal), revision)
    expect(wrapper.text()).toContain('Second page'); expect(wrapper.text()).not.toContain('First page')
    expect(wrapper.findAll('button').find(button => button.text() === 'Next')!.attributes('disabled')).toBeDefined()
    await wrapper.findAll('button').find(button => button.text() === 'Previous')!.trigger('click'); await flushPromises()
    expect(cloudSources.browse).toHaveBeenLastCalledWith(a.connection_id, [], 1, expect.any(AbortSignal), revision)
    expect(wrapper.text()).toContain('First page'); expect(wrapper.text()).not.toContain('Second page')
    wrapper.unmount()
  })
  it('refuses changed page bytes and refreshes from page one without the old revision', async () => {
    const revision = 'a'.repeat(64)
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [item()], next_page: 2, listing_revision: revision })
      .mockResolvedValueOnce({ items: [{ ...item(), name: 'Changed response must not show' }], next_page: null, listing_revision: 'b'.repeat(64) })
      .mockResolvedValueOnce({ items: [{ ...item(), name: 'Refreshed page' }], next_page: null, listing_revision: 'b'.repeat(64) })
    const wrapper = render(); await flushPromises()
    await wrapper.findAll('button').find(button => button.text() === 'Next')!.trigger('click'); await flushPromises()
    expect(wrapper.text()).toContain('This folder changed'); expect(wrapper.text()).not.toContain('Changed response must not show')
    await wrapper.findAll('button').find(button => button.text() === 'Refresh from first page')!.trigger('click'); await flushPromises()
    expect(cloudSources.browse).toHaveBeenLastCalledWith(a.connection_id, [], 1, expect.any(AbortSignal))
    expect(wrapper.text()).toContain('Refreshed page'); expect(wrapper.text()).not.toContain('This folder changed')
    wrapper.unmount()
  })
  it('clears Nextcloud revision and page when switching folders or accounts', async () => {
    const revision = 'a'.repeat(64)
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [{ ...item(), name: 'Photos', directory: true, locator: ['Photos'] }], next_page: 2, listing_revision: revision })
    const wrapper = render(); await flushPromises()
    await wrapper.findAll('button').find(button => button.text() === 'Photos')!.trigger('click'); await flushPromises()
    expect(cloudSources.browse).toHaveBeenLastCalledWith(a.connection_id, ['Photos'], 1, expect.any(AbortSignal))
    await wrapper.get('select[aria-label="Library"]').setValue(b.connection_id); await flushPromises()
    expect(cloudSources.browse).toHaveBeenLastCalledWith(b.connection_id, [], 1, expect.any(AbortSignal))
    wrapper.unmount()
  })
  it('shows a first-page recovery action for backend revision refusal and never presents stale rows', async () => {
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [item()], next_page: 2, listing_revision: 'a'.repeat(64) })
      .mockRejectedValueOnce(new Error('This folder changed; refresh it before continuing'))
    const wrapper = render(); await flushPromises()
    await wrapper.findAll('button').find(button => button.text() === 'Next')!.trigger('click'); await flushPromises()
    expect(wrapper.text()).toContain('Refresh from first page')
    expect(wrapper.text()).not.toContain('same-name.jpg')
    expect(wrapper.findAll('button').find(button => button.text() === 'Previous')!.attributes('disabled')).toBeDefined()
    wrapper.unmount()
  })
  it('refuses Nextcloud continuation without a revision but keeps Immich paging unchanged', async () => {
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [item()], next_page: 2 })
    const wrapper = render(); await flushPromises()
    expect(wrapper.text()).toContain('could not provide consistent pages')
    expect(wrapper.text()).not.toContain('same-name.jpg'); wrapper.unmount()
    vi.mocked(cloudSources.list).mockResolvedValue({ sources: [{ connection_id: a.connection_id, identity: { ...a, kind: 'immich' }, error: null }] })
    vi.mocked(cloudSources.browse).mockResolvedValue({ items: [item()], next_page: 2, listing_revision: null })
    const immich = render(); await flushPromises()
    await immich.findAll('button').find(button => button.text() === 'Next')!.trigger('click'); await flushPromises()
    expect(cloudSources.browse).toHaveBeenLastCalledWith(a.connection_id, [], 2, expect.any(AbortSignal))
    expect(immich.text()).toContain('same-name.jpg'); immich.unmount()
  })

  it('plays Immich video previews using the private scoped handle and releases on account switch', async () => {
    const video: SourceItem = { ...item({ ...a, kind: 'immich' }), name: 'Private movie.mov', mime_type: 'application/octet-stream', preview_kind: 'video', download: false }
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [video], next_page: null })
    const wrapper = render(); await flushPromises()
    await wrapper.get('button[aria-label="Preview Private movie.mov"]').trigger('click'); await flushPromises()
    expect(cloudSources.stream).toHaveBeenCalledWith(video, false, expect.any(AbortSignal))
    expect(wrapper.get('video').attributes('src')).toBe('/api/blob/cloud-source/cccccccc-cccc-4ccc-8ccc-cccccccccccc')
    expect(wrapper.get('video').attributes('controls')).toBeDefined()
    expect(wrapper.get('video').attributes('playsinline')).toBeDefined()
    expect(wrapper.find('img').exists()).toBe(false)
    expect(wrapper.find('button[aria-label="Download Private movie.mov"]').exists()).toBe(false)
    await wrapper.get('select[aria-label="Library"]').setValue(b.connection_id); await flushPromises()
    expect(wrapper.find('video').exists()).toBe(false)
    expect(cloudSources.release).toHaveBeenCalledWith('/api/blob/cloud-source/cccccccc-cccc-4ccc-8ccc-cccccccccccc')
    wrapper.unmount()
  })
  it('keeps derived Immich image previews as images and reports video decode failures', async () => {
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [{ ...item({ ...a, kind: 'immich' }), mime_type: 'application/octet-stream', preview_kind: 'image' }], next_page: null })
    const image = render(); await flushPromises()
    await image.get('button[aria-label="Preview same-name.jpg"]').trigger('click'); await flushPromises()
    expect(image.find('img').exists()).toBe(true); expect(image.find('iframe').exists()).toBe(false); image.unmount()
    vi.mocked(cloudSources.browse).mockResolvedValueOnce({ items: [{ ...item({ ...a, kind: 'immich' }), preview_kind: 'video' }], next_page: null })
    const video = render(); await flushPromises()
    await video.get('button[aria-label="Preview same-name.jpg"]').trigger('click'); await flushPromises()
    await video.get('video').trigger('error'); await flushPromises()
    expect(video.text()).toContain('The preview is unavailable or the file changed')
    expect(video.find('video').exists()).toBe(false); video.unmount()
  })

})
