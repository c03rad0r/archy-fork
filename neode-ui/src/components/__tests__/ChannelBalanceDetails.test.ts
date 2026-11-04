import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import ChannelBalanceDetails from '../ChannelBalanceDetails.vue'

describe('channel balance accounting', () => {
  it('shows the reserve requirement and allocation with its actual payer', async () => {
    const wrapper = mount(ChannelBalanceDetails, { props: { reserve: 1000, fee: 200, initiator: true } })
    expect(wrapper.text()).toContain('Local reserve requirement')
    expect(wrapper.text()).toContain('1,000 sats')
    expect(wrapper.text()).toContain('local payer')
    await wrapper.setProps({ fee: 500, initiator: false })
    expect(wrapper.text()).toContain('500 sats')
    expect(wrapper.text()).toContain('remote payer')
    expect(wrapper.text()).toContain('1,000 sats')
  })
  it('does not turn missing or malformed data into zero', () => {
    const wrapper = mount(ChannelBalanceDetails, { props: { reserve: -1, fee: null } })
    expect(wrapper.text().match(/Unavailable/g)).toHaveLength(2)
    expect(wrapper.text()).toContain('payer unknown')
    expect(wrapper.text()).not.toContain('0 sats')
  })
  it('retains a confirmed zero allocation', () => {
    expect(mount(ChannelBalanceDetails, { props: { reserve: 0, fee: 0 } }).text().match(/0 sats/g)).toHaveLength(2)
  })
})
