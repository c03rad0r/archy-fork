import { afterEach, describe, expect, it, vi } from 'vitest'
import { captureFeedbackScreenshot } from '../feedbackScreenshot'

afterEach(() => vi.restoreAllMocks())
describe('explicit private feedback screenshot', () => {
  it('does not request capture at module load', () => {
    const request = vi.fn()
    vi.stubGlobal('navigator', { mediaDevices: { getDisplayMedia: request } })
    expect(request).not.toHaveBeenCalled()
    vi.unstubAllGlobals()
  })
  it('stops every track and clears the source after failed capture without any upload', async () => {
    const stop = vi.fn()
    const video = { muted: false, srcObject: null, play: vi.fn().mockRejectedValue(new Error('denied')), pause: vi.fn() }
    const request = vi.fn().mockResolvedValue({ getTracks: () => [{ stop }] })
    vi.stubGlobal('navigator', { mediaDevices: { getDisplayMedia: request } })
    vi.spyOn(document, 'createElement').mockReturnValue(video as unknown as HTMLVideoElement)
    const fetch = vi.fn()
    vi.stubGlobal('fetch', fetch)
    await expect(captureFeedbackScreenshot()).rejects.toThrow('denied')
    expect(request).toHaveBeenCalledWith({ video: true, audio: false })
    expect(stop).toHaveBeenCalledTimes(1)
    expect(video.srcObject).toBeNull()
    expect(fetch).not.toHaveBeenCalled()
    vi.unstubAllGlobals()
  })
})
