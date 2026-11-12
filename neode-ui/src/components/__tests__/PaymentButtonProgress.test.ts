import { mount } from '@vue/test-utils'
import { expect, it } from 'vitest'
import PaymentButtonProgress from '../PaymentButtonProgress.vue'
it('keeps the approved spinner and action label without playful payment copy', async () => {
  const wrapper = mount(PaymentButtonProgress, { props: { label: 'Preparing your invoice…' } })
  expect(wrapper.attributes('aria-label')).toBe('Preparing your invoice…')
  expect(wrapper.text()).toBe('Preparing your invoice…')
  expect(wrapper.find('svg.animate-spin').exists()).toBe(true)
  expect(wrapper.html()).not.toContain('payment-character')
  await wrapper.setProps({ success: true })
  expect(wrapper.attributes('aria-label')).toBe('Payment complete')
  expect(wrapper.text()).toBe('Paid')
  expect(wrapper.find('svg.animate-spin').exists()).toBe(false)
  wrapper.unmount()
})
