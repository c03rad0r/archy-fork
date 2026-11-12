import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import NostrSignConsent from '../NostrSignConsent.vue'

const baseProps = {
  show: true,
  appName: 'GitWorkshop',
  method: 'signEvent',
  identityLabel: 'Personal',
  eventKind: 1621,
}

describe('NostrSignConsent', () => {
  it('renders as a contained absolute overlay, not a body teleport', () => {
    const wrapper = mount(NostrSignConsent, { props: baseProps })
    expect(wrapper.findComponent({ name: 'Teleport' }).exists()).toBe(false)
    expect(wrapper.find('.absolute.inset-0').exists()).toBe(true)
    expect(wrapper.text()).toContain('Approve this request?')
    expect(wrapper.text()).toContain('Git issue')
    expect(wrapper.find('.nostr-consent-actions').findAll('button').map(button => button.text())).toEqual(['Deny', 'Approve'])
  })

  it('uses the shared identity animation while the node signs', () => {
    const wrapper = mount(NostrSignConsent, { props: { ...baseProps, phase: 'signing' } })
    expect(wrapper.text()).toContain('Signing locally…')
    expect(wrapper.find('.nostr-orb-loading').exists()).toBe(true)
    expect(wrapper.findAll('.nostr-orb-segment')).toHaveLength(48)
    expect(wrapper.text()).not.toContain('Approve')
  })

  it('shows a short in-app completion state', () => {
    const wrapper = mount(NostrSignConsent, { props: { ...baseProps, phase: 'success' } })
    expect(wrapper.text()).toContain('Request signed')
    expect(wrapper.find('.nostr-orb-success').exists()).toBe(true)
  })

  describe('linked identities', () => {
    const linked = { ...baseProps, origin: 'linked', signerLabel: 'Hardware key' }

    it('waits for the signer instead of claiming local signing', () => {
      const text = mount(NostrSignConsent, { props: { ...linked, phase: 'signing' } }).text()
      expect(text).toContain('Waiting for your signer…')
      expect(text).toContain('Approve on Hardware key')
      expect(text).toContain('NIP-46 · signed on your signer')
      expect(text).toContain('Check the details on your signer before you approve.')
      expect(text).not.toContain('Signing locally')
      expect(text).not.toContain('Your key stays on this node')
      expect(text).not.toContain('signed locally')
    })

    it('falls back to "your signer" when the signer has no name', () => {
      const text = mount(NostrSignConsent, { props: { ...linked, signerLabel: undefined, phase: 'signing' } }).text()
      expect(text).toContain('Approve on your signer')
    })

    it('does not say a shared public key was signed', () => {
      const text = mount(NostrSignConsent, { props: { ...linked, method: 'getPublicKey', phase: 'signing' } }).text()
      expect(text).toContain('Sharing identity…')
      expect(text).toContain('Your key stays on your signer.')
      expect(text).not.toContain('signed on your signer')
      expect(text).not.toContain('Approve on')
    })

    it('keeps the review step unchanged', () => {
      const text = mount(NostrSignConsent, { props: linked }).text()
      expect(text).toContain('Approve this request?')
    })
  })

  it('keeps today\'s local copy for local identities', () => {
    const text = mount(NostrSignConsent, { props: { ...baseProps, origin: 'local', phase: 'signing' } }).text()
    expect(text).toContain('Signing locally…')
    expect(text).toContain('Your key stays on this node.')
    expect(text).toContain('NIP-07 · signed locally')
    expect(text).not.toContain('NIP-46')
  })
})
