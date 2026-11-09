import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import NodeDetailModal from '../NodeDetailModal.vue'
import type { FederatedNode } from '../types'
const node: FederatedNode = { did: 'did:key:observer', pubkey: 'test', onion: '', trust_level: 'observer', added_at: '' }
function setup() {
  return mount(NodeDetailModal, { props: { node, dwnSyncDotClass: '', dwnSyncLabel: '', dwnMessageCount: '0', dwnLastSync: '', dwnSyncing: false, deploying: false, deployResult: '' }, global: { stubs: { Teleport: true } } })
}
describe('Node removal', () => {
  it('resets confirmation for the next node', async () => {
    const w = setup()
    await w.findAll('button').find(b => b.text() === 'Remove from observing')!.trigger('click')
    expect(w.text()).toContain('Stop observing this node?')
    await w.setProps({ node: null })
    await w.setProps({ node: { ...node, did: 'did:key:next', trust_level: 'trusted' } })
    expect(w.text()).toContain('Remove from federation')
    expect(w.text()).not.toContain('Confirm remove')
  })
  it('shows success after removal and disables duplicate submission', async () => {
    const w = setup()
    await w.findAll('button').find(b => b.text() === 'Remove from observing')!.trigger('click')
    await w.setProps({ removing: true })
    expect(w.findAll('button').find(b => b.text() === 'Removing…')!.attributes('disabled')).toBeDefined()
    await w.setProps({ removing: false, removed: true })
    expect(w.get('[role="status"]').text()).toContain('Removed from observing')
    expect(w.text()).not.toContain('Confirm remove')
    await w.findAll('button').find(b => b.text() === 'Done')!.trigger('click')
    expect(w.emitted('close')).toHaveLength(1)
  })
})
