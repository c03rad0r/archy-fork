import { mount } from '@vue/test-utils'
import { afterEach, expect, it, vi } from 'vitest'
import PaymentButtonProgress from '../PaymentButtonProgress.vue'
afterEach(() => vi.useRealTimers())
it('cycles playful text without announcing fictitious block waiting or success', async () => {
  vi.useFakeTimers()
  const wrapper = mount(PaymentButtonProgress, { props: { label: 'Preparing your invoice…' } })
  expect(wrapper.attributes('aria-label')).toBe('Preparing your invoice…')
  await vi.advanceTimersByTimeAsync(2800)
  expect(wrapper.text()).toContain('Decentralisation.')
  expect(wrapper.find('.payment-tick').exists()).toBe(false)
  await vi.advanceTimersByTimeAsync(2800 * 3)
  expect(wrapper.text()).not.toContain('Next block.')
  await wrapper.setProps({ success: true })
  expect(wrapper.attributes('aria-label')).toBe('Payment complete')
  expect(wrapper.find('.payment-tick').exists()).toBe(true)
  wrapper.unmount()
  expect(vi.getTimerCount()).toBe(0)
})
