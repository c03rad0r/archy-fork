import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call } }))
import SshLoginCard from '../SshLoginCard.vue'
enableAutoUnmount(afterEach)
const state = { owner: 'optiplex', password_login: false, keys: [] }
beforeEach(() => { call.mockReset(); call.mockResolvedValue(state) })

describe('SSH login settings', () => {
  it('shows the actual owner and toggles only password login', async () => {
    const w = mount(SshLoginCard); await flushPromises()
    expect(w.text()).toContain('optiplex')
    call.mockResolvedValue({ ...state, password_login: true })
    await w.get('[role="switch"]').trigger('click'); await flushPromises()
    expect(call).toHaveBeenLastCalledWith(expect.objectContaining({ method: 'system.ssh-access.set-password', params: { enabled: true } }))
    expect(w.get('[role="switch"]').attributes('aria-checked')).toBe('true')
  })
  it('keeps the actual state and shows errors when enabling fails', async () => {
    const w = mount(SshLoginCard); await flushPromises()
    call.mockRejectedValue(new Error('Other SSH policy prevents applying this setting'))
    await w.get('[role="switch"]').trigger('click'); await flushPromises()
    expect(w.get('[role="alert"]').text()).toContain('Other SSH policy')
    expect(w.get('[role="switch"]').attributes('aria-checked')).toBe('false')
  })
  it('adds a labelled public key and removes it by fingerprint', async () => {
    const w = mount(SshLoginCard); await flushPromises()
    await w.get('#ssh-key-label').setValue('Laptop')
    await w.get('#ssh-public-key').setValue('ssh-ed25519 AAAA')
    call.mockResolvedValue({ ...state, keys: [{ label: 'Laptop', fingerprint: 'SHA256:test' }] })
    await w.get('form').trigger('submit'); await flushPromises()
    expect(call).toHaveBeenLastCalledWith(expect.objectContaining({ method: 'system.ssh-access.add-key', params: { public_key: 'ssh-ed25519 AAAA', label: 'Laptop' } }))
    expect(w.text()).toContain('SHA256:test')
    expect((w.get('#ssh-public-key').element as HTMLTextAreaElement).value).toBe('')
    call.mockResolvedValue(state)
    await w.get('[aria-label="Remove SSH key Laptop"]').trigger('click'); await flushPromises()
    expect(call).toHaveBeenLastCalledWith(expect.objectContaining({ method: 'system.ssh-access.remove-key', params: { fingerprint: 'SHA256:test' } }))
  })
  it('preserves key input when the host rejects it', async () => {
    const w = mount(SshLoginCard); await flushPromises()
    await w.get('#ssh-public-key').setValue('invalid key')
    call.mockRejectedValue(new Error('Paste one SSH public key'))
    await w.get('form').trigger('submit'); await flushPromises()
    expect((w.get('#ssh-public-key').element as HTMLTextAreaElement).value).toBe('invalid key')
    expect(w.get('[role="alert"]').text()).toContain('public key')
  })
})
