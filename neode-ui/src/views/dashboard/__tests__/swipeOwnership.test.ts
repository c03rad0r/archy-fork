import { describe, expect, it } from 'vitest'
import { shouldSuppressDashboardSwipe } from '../swipeOwnership'

describe('dashboard swipe ownership', () => {
  it('keeps screenshot and Connected Nodes gestures inside their nested controls', () => {
    const root = document.createElement('div')
    root.innerHTML = '<div data-no-parent-swipe><button><img></button></div>'
    const image = root.querySelector('img')!
    expect(shouldSuppressDashboardSwipe(image)).toBe(true)
    expect(shouldSuppressDashboardSwipe(root)).toBe(false)
  })

  it('preserves app icon and category strip ownership without suppressing ordinary content', () => {
    const root = document.createElement('div')
    root.innerHTML = '<div class="app-icon-item"><span></span></div><div class="mobile-category-strip"><button></button></div><p>Page</p>'
    expect(shouldSuppressDashboardSwipe(root.querySelector('.app-icon-item span'))).toBe(true)
    expect(shouldSuppressDashboardSwipe(root.querySelector('.mobile-category-strip button'))).toBe(true)
    expect(shouldSuppressDashboardSwipe(root.querySelector('p'))).toBe(false)
    expect(shouldSuppressDashboardSwipe(null)).toBe(false)
  })
})
