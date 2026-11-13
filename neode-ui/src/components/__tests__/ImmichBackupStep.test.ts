import { mount, flushPromises } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import ImmichBackupStep from '../ImmichBackupStep.vue'
import { GOALS } from '@/data/goals'
import { IMMICH_ANDROID_DOWNLOAD } from '@/views/goals/immichBackup'

const { push, openSession, discover, browse } = vi.hoisted(() => ({
  push: vi.fn(), openSession: vi.fn(), discover: vi.fn(), browse: vi.fn(),
}))
vi.mock('vue-router', () => ({ useRouter: () => ({ push }) }))
vi.mock('@/stores/appLauncher', () => ({ useAppLauncherStore: () => ({ openSession }) }))
vi.mock('@/api/cloud-sources', () => ({ cloudSources: { discover, browse } }))
vi.mock('qrcode', () => ({ toDataURL: vi.fn().mockResolvedValue('data:image/png;base64,qr') }))

const source = { connection_id: 'fixture-id', identity: { kind: 'immich' }, error: null }
const render = (stepId: string) => mount(ImmichBackupStep, { props: { stepId } })

beforeEach(() => { vi.clearAllMocks() })

describe('Android Immich backup goal', () => {
  it('replaces the Nextcloud goal without reusing its completed progress ID', () => {
    expect(GOALS.some(goal => goal.id === 'store-files')).toBe(false)
    const goal = GOALS.find(item => item.id === 'backup-photos-videos')!
    expect(goal.requiredApps).toEqual(['immich'])
    expect(goal.steps.map(step => step.id)).toEqual([
      'install-immich-server', 'install-immich-android', 'create-immich-account',
      'connect-immich-android', 'enable-immich-android-backup',
      'connect-immich-cloud', 'verify-immich-asset',
    ])
  })

  it('shows the official Android link and a desktop QR without downloading or completing automatically', async () => {
    const wrapper = render('install-immich-android')
    await flushPromises()
    expect(wrapper.get('a').attributes('href')).toBe(IMMICH_ANDROID_DOWNLOAD)
    expect(wrapper.get('img').attributes('src')).toBe('data:image/png;base64,qr')
    expect(wrapper.emitted('completed')).toBeUndefined()
    await wrapper.get('button').trigger('click')
    expect(wrapper.emitted('completed')).toHaveLength(1)
  })

  it('opens Immich for account setup without handling credentials', async () => {
    const wrapper = render('create-immich-account')
    await wrapper.get('button').trigger('click')
    expect(openSession).toHaveBeenCalledWith('immich')
    expect(wrapper.emitted('completed')).toBeUndefined()
  })

  it('makes Android home-server sign-in a separate manual step', async () => {
    const wrapper = render('connect-immich-android')
    expect(wrapper.text()).toContain('server address')
    await wrapper.findAll('button')[0]!.trigger('click')
    expect(openSession).toHaveBeenCalledWith('immich')
    expect(wrapper.emitted('completed')).toBeUndefined()
    await wrapper.findAll('button')[1]!.trigger('click')
    expect(wrapper.emitted('completed')).toHaveLength(1)
  })

  it('requires a healthy saved Immich connection before advancing', async () => {
    discover.mockResolvedValueOnce({ sources: [{ ...source, error: 'not ready' }] })
      .mockResolvedValueOnce({ sources: [source] })
    const wrapper = render('connect-immich-cloud')
    await wrapper.findAll('button')[0]!.trigger('click')
    expect(push).toHaveBeenCalledWith({ path: '/dashboard/cloud', query: { tab: 'libraries' } })
    await wrapper.findAll('button')[1]!.trigger('click'); await flushPromises()
    expect(wrapper.emitted('completed')).toBeUndefined()
    await wrapper.findAll('button')[1]!.trigger('click'); await flushPromises()
    expect(discover).toHaveBeenCalledWith('immich')
    expect(wrapper.emitted('completed')).toHaveLength(1)
  })

  it('finds actual media metadata, then waits for the user to open their backed-up asset', async () => {
    discover.mockResolvedValue({ sources: [source] })
    browse.mockResolvedValueOnce({ items: [{ directory: true, mime_type: 'image/jpeg' }], next_page: 2 })
      .mockResolvedValueOnce({ items: [{ directory: false, mime_type: 'video/mp4' }], next_page: null })
    const wrapper = render('verify-immich-asset')
    await wrapper.get('button').trigger('click'); await flushPromises()
    expect(browse).toHaveBeenNthCalledWith(1, 'fixture-id', [], 1)
    expect(browse).toHaveBeenNthCalledWith(2, 'fixture-id', [], 2)
    expect(wrapper.text()).toContain('A photo or video is listed')
    expect(wrapper.emitted('completed')).toBeUndefined()
    await wrapper.findAll('button')[2]!.trigger('click')
    expect(wrapper.emitted('completed')).toHaveLength(1)
  })
})
