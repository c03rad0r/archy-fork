import { describe, expect, it } from 'vitest'
import { GOALS } from '@/data/goals'
import { isChannelStep, lightningSetupError } from '../lightningCompletion'
const inbound = { active: true, status: 'active', remote_balance: 6000000, local_balance: 0, remote_pubkey: 'peer-a' }
describe('Lightning setup completion', () => {
  it('recognizes all shipped Lightning channel steps after the funding choice', () => {
    for (const id of ['accept-payments', 'open-a-shop', 'run-lightning-node']) {
      const steps = GOALS.find(g => g.id === id)!.steps
      expect(steps.findIndex(s => isChannelStep(s.id))).toBeGreaterThan(steps.findIndex(s => s.action === 'fund'))
    }
  })
  it.each(['pending_open', 'closing', 'force_closing', 'inactive'])('does not accept %s channels', status => {
    expect(lightningSetupError('accept-payments', [{ ...inbound, status }])).toBeTruthy()
  })
  it('rejects disconnected and absent channels', () => {
    expect(lightningSetupError('accept-payments', [])).toBeTruthy()
    expect(lightningSetupError('accept-payments', [{ ...inbound, active: false }])).toBeTruthy()
  })
  it('requires inbound for receiving goals, not a wallet deposit', () => {
    expect(lightningSetupError('accept-payments', [{ ...inbound, remote_balance: 0, local_balance: 6000000 }])).toContain('inbound')
    expect(lightningSetupError('accept-payments', [inbound])).toBeNull()
    expect(lightningSetupError('open-a-shop', [inbound])).toBeNull()
  })
  it('requires separate peers and both liquidity directions for routing readiness', () => {
    expect(lightningSetupError('run-lightning-node', [inbound])).toContain('two peers')
    expect(lightningSetupError('run-lightning-node', [inbound, { ...inbound, local_balance: 100000 }])).toBeTruthy()
    expect(lightningSetupError('run-lightning-node', [inbound, { ...inbound, remote_pubkey: 'peer-b', local_balance: 100000 }])).toBeNull()
  })
})
