import { rpcClient } from './rpc-client'
import type { AppCredentialsResponse } from '@/types/api'

interface CredentialCapabilityResponse {
  capability: string
  expires_in_ms: number
}

/**
 * Fetch package credentials through a one-use capability held only in trusted
 * dashboard memory. The capability is never persisted, logged, cached or sent
 * to mounted app code.
 */
export async function fetchPackageCredentials(
  appId: string,
  options: { signal?: AbortSignal; timeout?: number } = {},
): Promise<AppCredentialsResponse> {
  const authority = await rpcClient.call<CredentialCapabilityResponse>({
    method: 'package.credentials-authorize',
    params: { app_id: appId },
    signal: options.signal,
    timeout: options.timeout ?? 5000,
    maxRetries: 1,
    dedup: false,
  })
  if (!authority?.capability) throw new Error('Credential capability unavailable')

  return rpcClient.call<AppCredentialsResponse>({
    method: 'package.credentials',
    params: { app_id: appId, capability: authority.capability },
    signal: options.signal,
    timeout: options.timeout ?? 5000,
    maxRetries: 1,
    dedup: false,
  })
}
