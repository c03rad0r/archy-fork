import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useViewerHistory } from '../useViewerHistory'

let state: Record<string, unknown>
const base = { current: '/files', position: 4, scroll: { left: 0, top: 300 }, customState: 'preserved' }
function pop() {
  state = { ...base }
  window.dispatchEvent(new PopStateEvent('popstate', { state }))
}
beforeEach(() => {
  state = { ...base }
  vi.useFakeTimers()
  vi.spyOn(window.history, 'state', 'get').mockImplementation(() => state)
  vi.spyOn(window.history, 'pushState').mockImplementation(value => { state = value })
  vi.spyOn(window.history, 'back').mockImplementation(() => {})
})
afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers() })

describe('viewer Back sequencing', () => {
  it('waits beyond 250 ms and keeps a late Back from consuming a new viewer', async () => {
    const first = useViewerHistory(vi.fn())
    await first.acquire()
    let closed = false
    const release = first.release().then(() => { closed = true })
    await vi.advanceTimersByTimeAsync(10_000)
    expect(closed).toBe(false)
    const onBack = vi.fn()
    const second = useViewerHistory(onBack)
    const acquired = second.acquire()
    await Promise.resolve()
    expect(window.history.pushState).toHaveBeenCalledTimes(1)
    pop()
    await release
    await acquired
    expect(closed).toBe(true)
    expect(window.history.pushState).toHaveBeenCalledTimes(2)
    expect(state).toMatchObject({ ...base, position: 5 })
    expect(onBack).not.toHaveBeenCalled()
    pop()
    expect(onBack).toHaveBeenCalledOnce()
    await second.release()
  })

  it('cancels a queued entry if its modal unmounts before the old Back arrives', async () => {
    const first = useViewerHistory(vi.fn())
    await first.acquire()
    const release = first.release()
    const second = useViewerHistory(vi.fn())
    const acquired = second.acquire()
    await second.release()
    pop()
    await release
    await acquired
    expect(window.history.pushState).toHaveBeenCalledTimes(1)
    expect(state).toEqual(base)
  })

  it('releases exactly one entry when close and unmount both request cleanup', async () => {
    const viewer = useViewerHistory(vi.fn())
    await viewer.acquire()
    const first = viewer.release(), second = viewer.release()
    expect(window.history.back).toHaveBeenCalledOnce()
    pop()
    await Promise.all([first, second])
  })
})
