import type { AppCredentialsResponse } from '@/types/api'

/** Missing credentials are unknown, not proof that an app uses factory defaults. */
export function resolveAppCredentials(_appId: string, response?: AppCredentialsResponse | null): AppCredentialsResponse | null {
  return response?.credentials?.length ? response : null
}

/** Only an explicit false suppresses the launch prompt, not the details card. */
export function shouldPromptBeforeLaunch(credentials: AppCredentialsResponse): boolean {
  return credentials.prompt_before_launch !== false
}
