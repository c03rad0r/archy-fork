import type { AppCredentialsResponse } from '@/types/api'

const FALLBACK_CREDENTIALS: Record<string, AppCredentialsResponse> = {
  filebrowser: {
    title: 'File Browser credentials',
    description: 'Use these credentials when File Browser asks you to sign in.',
    credentials: [
      { label: 'Username', value: 'admin' },
      { label: 'Password', value: 'admin', sensitive: true },
    ],
  },
  photoprism: {
    title: 'PhotoPrism credentials',
    description: 'Use these credentials when PhotoPrism asks you to sign in.',
    credentials: [
      { label: 'Username', value: 'admin' },
      { label: 'Password', value: 'archipelago', sensitive: true },
    ],
  },
}

export function resolveAppCredentials(appId: string, response?: AppCredentialsResponse | null): AppCredentialsResponse | null {
  if (response?.credentials?.length) return response
  return FALLBACK_CREDENTIALS[appId] ?? null
}

/** Whether these credentials belong in the pre-launch modal. Only an explicit
 * `prompt_before_launch: false` opts out: an API key for an external client
 * (Qortal Hub) is not something the app's own UI asks for. */
export function shouldPromptBeforeLaunch(credentials: AppCredentialsResponse): boolean {
  return credentials.prompt_before_launch !== false
}
