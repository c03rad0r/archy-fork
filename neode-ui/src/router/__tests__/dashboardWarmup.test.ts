import { afterEach, describe, expect, it, vi } from 'vitest'
import { defineComponent } from 'vue'
import { createMemoryHistory, createRouter } from 'vue-router'
import { scheduleDashboardWarmup } from '../dashboardWarmup'

describe('dashboard code warmup', () => {
  afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks() })
  it('loads code without navigating or mounting, and navigation reuses it', async () => {
    vi.useFakeTimers()
    const setup = vi.fn(() => () => null)
    const load = vi.fn(async () => defineComponent({ setup }))
    const router = createRouter({ history: createMemoryHistory(), routes: [
      { path: '/dashboard', component: defineComponent({ render: () => null }) },
      { path: '/dashboard/apps', component: load },
    ] })
    await router.push('/dashboard')
    const stop = scheduleDashboardWarmup(router, ['/dashboard/apps'])
    await vi.advanceTimersByTimeAsync(3000)
    expect(load).toHaveBeenCalledOnce()
    expect(setup).not.toHaveBeenCalled()
    expect(router.currentRoute.value.path).toBe('/dashboard')
    await router.push('/dashboard/apps')
    expect(load).toHaveBeenCalledOnce()
    stop()
  })
  it('stops queued work when the dashboard unmounts', async () => {
    vi.useFakeTimers()
    const resolve = vi.fn()
    const stop = scheduleDashboardWarmup({ resolve } as any, ['/dashboard/apps'])
    stop()
    await vi.advanceTimersByTimeAsync(10000)
    expect(resolve).not.toHaveBeenCalled()
  })
  it('does not fetch while offline', async () => {
    vi.useFakeTimers()
    vi.spyOn(navigator, 'onLine', 'get').mockReturnValue(false)
    const resolve = vi.fn()
    const stop = scheduleDashboardWarmup({ resolve } as any, ['/dashboard/apps'])
    await vi.advanceTimersByTimeAsync(10000)
    expect(resolve).not.toHaveBeenCalled()
    stop()
  })
  it('respects data saver', async () => {
    vi.useFakeTimers()
    const previous = Object.getOwnPropertyDescriptor(navigator, 'connection')
    Object.defineProperty(navigator, 'connection', { configurable: true, value: { saveData: true } })
    const resolve = vi.fn()
    const stop = scheduleDashboardWarmup({ resolve } as any, ['/dashboard/apps'])
    try {
      await vi.advanceTimersByTimeAsync(10000)
      expect(resolve).not.toHaveBeenCalled()
    } finally {
      stop()
      if (previous) Object.defineProperty(navigator, 'connection', previous)
      else Reflect.deleteProperty(navigator, 'connection')
    }
  })
  it('leaves a failed preload retryable by navigation', async () => {
    vi.useFakeTimers()
    const page = defineComponent({ render: () => null })
    const load = vi.fn().mockRejectedValueOnce(new Error('offline')).mockResolvedValue(page)
    const router = createRouter({ history: createMemoryHistory(), routes: [
      { path: '/dashboard', component: page },
      { path: '/dashboard/apps', component: load },
    ] })
    await router.push('/dashboard')
    const stop = scheduleDashboardWarmup(router, ['/dashboard/apps'])
    await vi.advanceTimersByTimeAsync(3000)
    await router.push('/dashboard/apps')
    expect(router.currentRoute.value.path).toBe('/dashboard/apps')
    expect(load).toHaveBeenCalledTimes(2)
    stop()
  })
})
