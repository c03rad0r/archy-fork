import { shallowMount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import AppScreenshotGallery from '../AppScreenshotGallery.vue'
import { shouldSuppressDashboardSwipe } from '@/views/dashboard/swipeOwnership'

describe('AppScreenshotGallery swipe ownership', () => {
  it('lets the screenshot strip scroll without changing dashboard tabs', () => {
    const wrapper = shallowMount(AppScreenshotGallery, {
      props: {
        screenshots: [{ src: '/test.webp', alt: 'Test screenshot' }],
        label: 'Screenshots',
        emptyLabel: 'No screenshots',
      },
    })
    const strip = wrapper.get('.screenshot-strip')
    expect(strip.attributes()).toHaveProperty('data-no-parent-swipe')
    expect(shouldSuppressDashboardSwipe(strip.get('img').element)).toBe(true)
  })
})
