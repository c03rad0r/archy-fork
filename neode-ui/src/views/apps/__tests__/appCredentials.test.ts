import { describe, expect, it } from 'vitest'
import { resolveAppCredentials, shouldPromptBeforeLaunch } from '../appCredentials'

describe('resolveAppCredentials', () => {
  it('uses backend credentials when they are available', () => {
    expect(resolveAppCredentials('filebrowser', {
      title: 'Backend credentials',
      credentials: [{ label: 'Password', value: 'secret' }],
    })?.credentials[0]?.value).toBe('secret')
  })

  it.each(['filebrowser', 'photoprism', 'qortal'])('does not invent defaults for %s when credentials are unavailable', (appId) => {
    for (const response of [undefined, null, { credentials: [] }]) {
      expect(resolveAppCredentials(appId, response)).toBeNull()
    }
  })

  it('preserves the server supplied credential card without replacement', () => {
    const response = { title: 'Connect Qortal Hub', prompt_before_launch: false, credentials: [{ label: 'API key', value: 'synthetic', sensitive: true }] }
    expect(resolveAppCredentials('qortal', response)).toBe(response)
  })

  it.each([false, true, undefined])('only explicit false skips the launch prompt: %s', (prompt) => {
    expect(shouldPromptBeforeLaunch({ prompt_before_launch: prompt, credentials: [] })).toBe(prompt !== false)
  })

  it('does not invent credentials for unknown apps', () => {
    expect(resolveAppCredentials('unknown', { credentials: [] })).toBeNull()
  })
})

describe('shouldPromptBeforeLaunch', () => {
  const credentials = [{ label: 'API key', value: 'k', sensitive: true }]

  it('keeps the historical pre-launch prompt when the backend says nothing', () => {
    expect(shouldPromptBeforeLaunch({ credentials })).toBe(true)
  })

  it('honours a manifest that asks for the prompt', () => {
    expect(shouldPromptBeforeLaunch({ prompt_before_launch: true, credentials })).toBe(true)
  })

  it('skips the prompt for app-page-only credentials', () => {
    expect(shouldPromptBeforeLaunch({ prompt_before_launch: false, credentials })).toBe(false)
  })
})
