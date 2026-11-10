import type { AppCredentialsResponse } from '@/types/api'

/** Missing credentials are unknown, not proof that an app uses factory defaults. */
export function resolveAppCredentials(_appId: string, response?: AppCredentialsResponse | null): AppCredentialsResponse | null {
  return response?.credentials?.length ? response : null
}

/** Only an explicit false suppresses the launch prompt, not the details card. */
export function shouldPromptBeforeLaunch(credentials: AppCredentialsResponse): boolean {
  return credentials.prompt_before_launch !== false
}

/** Platform-provisioned UI logins, matching the managed credential providers.
 * Nostr apps and unknown apps never get a login-details affordance. */
export const APP_LOGIN_CREDENTIALS = new Set(['filebrowser', 'datum', 'photoprism', 'grafana', 'portainer'])
/** Preserve the original four login interstitials; never fetch secrets on launch. */
export const CREDENTIAL_INTERSTITIAL_APPS = new Set(['filebrowser', 'datum', 'photoprism', 'portainer'])
