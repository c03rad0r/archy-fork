import { describe, expect, it } from 'vitest'
import { resolveAppCredentials, shouldPromptBeforeLaunch } from '../appCredentials'

describe('resolveAppCredentials', () => {
  it('uses backend credentials when they are available', () => {
    expect(resolveAppCredentials('filebrowser', {
      title: 'Backend credentials',
      credentials: [{ label: 'Password', value: 'secret' }],
    })?.credentials[0]?.value).toBe('secret')
  })

  it('falls back to File Browser default credentials when backend data is not available', () => {
    const result = resolveAppCredentials('filebrowser', { credentials: [] })

    expect(result?.title).toBe('File Browser credentials')
    expect(result?.credentials).toEqual([
      { label: 'Username', value: 'admin' },
      { label: 'Password', value: 'admin', sensitive: true },
    ])
  })

  it('falls back to PhotoPrism manifest credentials when backend data is not available', () => {
    const result = resolveAppCredentials('photoprism', { credentials: [] })

    expect(result?.title).toBe('PhotoPrism credentials')
    expect(result?.credentials).toEqual([
      { label: 'Username', value: 'admin' },
      { label: 'Password', value: 'archipelago', sensitive: true },
    ])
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
