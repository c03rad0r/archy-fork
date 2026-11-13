import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import BetaFeedbackReview from '../BetaFeedbackReview.vue'
import { feedbackIdentities, collectFeedback, publishFeedback } from '@/services/betaFeedback'
vi.mock('@/services/betaFeedback', () => ({
  feedbackIdentities: vi.fn().mockResolvedValue([{ id: 'public', name: 'Profile', nostr_pubkey: 'a'.repeat(64), is_node: false }]),
  listFeedback: vi.fn().mockResolvedValue({ reports: [], unavailable: 0 }),
  collectFeedback: vi.fn(), loadFeedback: vi.fn(), feedbackDestinations: vi.fn(), prepareFeedback: vi.fn(), retainedScreenshot: vi.fn(), stageScreenshot: vi.fn(), removeScreenshot: vi.fn(), publishFeedback: vi.fn(),
}))
vi.mock('@/services/feedbackScreenshot', () => ({ captureFeedbackScreenshot: vi.fn() }))
beforeEach(() => vi.clearAllMocks())
describe('reusable beta feedback review', () => {
  it('does not open or collect on mounting when no trigger requested it', async () => {
    const wrapper = mount(BetaFeedbackReview, { props: { open: false } })
    await flushPromises()
    expect(wrapper.find('[role=dialog]').exists()).toBe(false)
    expect(feedbackIdentities).not.toHaveBeenCalled(); expect(collectFeedback).not.toHaveBeenCalled(); expect(publishFeedback).not.toHaveBeenCalled()
  })
  it('opens a contained review with an explicit close button, without collection or publication', async () => {
    const wrapper = mount(BetaFeedbackReview, { props: { open: true } })
    await flushPromises()
    expect(wrapper.find('[role=dialog]').exists()).toBe(true)
    expect(feedbackIdentities).toHaveBeenCalledTimes(1)
    expect(collectFeedback).not.toHaveBeenCalled(); expect(publishFeedback).not.toHaveBeenCalled()
    await wrapper.get('button[aria-label="Close beta feedback"]').trigger('click')
    expect(wrapper.emitted('close')).toHaveLength(1)
  })
})
