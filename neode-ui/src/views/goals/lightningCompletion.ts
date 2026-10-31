export const CHANNEL_STEP_IDS = ['open-channel', 'open-channels', 'open-zeus-channel']
export function isChannelStep(id: string): boolean { return CHANNEL_STEP_IDS.includes(id) }
export interface SetupChannel { active: boolean; status?: string; remote_balance: number; local_balance: number; remote_pubkey?: string }
/** Pending, closing and disconnected channels never establish readiness. */
export function lightningSetupError(goal: string, channels: SetupChannel[]): string | null {
  const active = channels.filter(c => c.active && (!c.status || c.status === 'active'))
  if (!active.length) return 'No active channel yet. Wait for funding confirmations and a live peer connection, then check again.'
  const inbound = active.some(c => Number(c.remote_balance) > 0)
  if (!inbound) return 'Receiving requires inbound liquidity. A locally funded channel alone does not provide it.'
  const canRouteBetweenPeers = active.some(incoming => Number(incoming.remote_balance) > 0 && incoming.remote_pubkey &&
    active.some(outgoing => Number(outgoing.local_balance) > 0 && outgoing.remote_pubkey && outgoing.remote_pubkey !== incoming.remote_pubkey))
  if (goal === 'run-lightning-node' && !canRouteBetweenPeers) {
    return 'Routing requires active channels to at least two peers and liquidity in both directions. A single inbound channel can receive, but is not a routing setup.'
  }
  return null
}
