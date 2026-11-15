import { appCredentialPresentation } from '@/views/discover/curatedApps'
import type { AppCredentialsResponse } from '@/types/api'

/** Missing credentials are unknown, not proof that an app uses factory defaults. */
export function resolveAppCredentials(_appId: string, response?: AppCredentialsResponse | null): AppCredentialsResponse | null {
  return response?.credentials?.length ? response : null
}

/** Only an explicit false suppresses the launch prompt, not the details card. */
export function shouldPromptBeforeLaunch(credentials: AppCredentialsResponse): boolean {
  return credentials.prompt_before_launch !== false
}

/** Legacy platform-provisioned UI logins. Unknown apps need an explicit
 * verified credential declaration before showing a login-details affordance. */
export const APP_LOGIN_CREDENTIALS = new Set(['filebrowser', 'datum', 'photoprism', 'grafana', 'portainer'])
/** Show managed login details in the original four app launch interstitials. */
export const CREDENTIAL_INTERSTITIAL_APPS = new Set(['filebrowser', 'datum', 'photoprism', 'portainer'])

/** Legacy providers remain available on old catalogs. New apps declare cards
 * and launch prompts in signed metadata without changing this list. */
export function hasAppCredentialDetails(appId: string, toolbar = false): boolean {
  const declared = appCredentialPresentation(appId)
  if (declared) return !toolbar || declared.promptBeforeLaunch
  return APP_LOGIN_CREDENTIALS.has(appId) || (!toolbar && appId === 'qortal')
}
export function appNeedsCredentialPrompt(appId: string): boolean {
  return appCredentialPresentation(appId)?.promptBeforeLaunch ?? CREDENTIAL_INTERSTITIAL_APPS.has(appId)
}
