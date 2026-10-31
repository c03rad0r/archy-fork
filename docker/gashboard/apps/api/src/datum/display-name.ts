// Presentation only: user agents are not unique accounting identities.
// Never fall back to a payout address, worker login or network address.
export function minerDisplayName(miner: { userAgent?: string }): string {
  return miner.userAgent?.trim() || "Unknown miner";
}
