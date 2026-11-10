import { beforeEach, describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import { createPinia } from 'pinia'

const request = vi.hoisted(() => vi.fn())
vi.mock('@aiui/app/utils/api-fetch', () => ({ apiFetch: request }))
vi.mock('@aiui/app/plugins', () => ({ initializePlugins: async () => {} }))
vi.mock('@aiui/app/App.vue', () => ({ default: { template: '<slot />' } }))
vi.mock('@aiui/app/pages/ChatPage.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@aiui/app/stores/chat', () => ({ flushPendingSaves: vi.fn(), useChatStore: vi.fn() }))
vi.mock('@aiui/app/composables/useContentPanel', () => ({ useContentPanel: () => ({ resetSession: vi.fn() }) }))
vi.mock('@aiui/app/composables/usePlayer', () => ({ usePlayer: () => ({ clearQueue: vi.fn() }) }))
import NativeShell from '@aiui/app/NativeShell.vue'
import { resetComparisonSession, useComparisonMode } from '../useComparisonMode'
import { resetCodeContextSession, useCodeContext } from '../useCodeContext'

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason: Error) => void
  const promise = new Promise<T>((accept, fail) => { resolve = accept; reject = fail })
  return { promise, resolve, reject }
}
function mountSession() { return mount(NativeShell, { global: { plugins: [createPinia()] } }) }
type Stream = Parameters<ReturnType<typeof useComparisonMode>['streamBothModels']>[0]
function controlledStream() {
  const calls: { token(text: string): void; error(text: string): void; signal: AbortSignal; finish(): void }[] = []
  const stream: Stream = (_provider, _model, _messages, token, error, signal) => new Promise<void>(resolve => { calls.push({ token, error, signal, finish: resolve }) })
  return { calls, stream }
}
beforeEach(() => { resetComparisonSession(); resetCodeContextSession(); request.mockReset() })

describe('native transient state teardown', () => {
  it('clears comparison responses on real shell unmount and refuses late tokens/errors, preserving model preferences', async () => {
    const shell = mountSession()
    const comparison = useComparisonMode()
    comparison.setModel(1, 'local', 'user-selected-model')
    comparison.comparisonEnabled.value = true
    const feed = controlledStream()
    const pending = comparison.streamBothModels(feed.stream, [{ role: 'user', content: 'private prompt' }])
    feed.calls[0]!.token('private response one')
    feed.calls[1]!.token('private response two')
    expect(comparison.response1.value).toBe('private response one')
    expect(comparison.response2.value).toBe('private response two')
    shell.unmount()
    expect(comparison.response1.value).toBe('')
    expect(comparison.response2.value).toBe('')
    expect(comparison.comparisonEnabled.value).toBe(false)
    expect(comparison.model1.value).toEqual({ provider: 'local', model: 'user-selected-model' })
    for (const call of feed.calls) {
      expect(call.signal.aborted).toBe(true)
      call.token('late private token')
      call.error('late private error')
      call.finish()
    }
    await pending
    expect(comparison.response1.value).toBe('')
    expect(comparison.response2.value).toBe('')
    expect(comparison.error1.value).toBeNull()
    expect(comparison.error2.value).toBeNull()
    expect(comparison.isAnyStreaming.value).toBe(false)
  })

  it('an old comparison completion cannot clear or cancel a new session stream', async () => {
    const first = mountSession()
    const comparison = useComparisonMode()
    const old = controlledStream()
    const oldPending = comparison.streamBothModels(old.stream, [])
    first.unmount()
    const second = mountSession()
    const current = controlledStream()
    const newPending = comparison.streamBothModels(current.stream, [])
    current.calls[0]!.token('new session response')
    for (const call of old.calls) { call.token('stale'); call.finish() }
    await oldPending
    expect(comparison.response1.value).toBe('new session response')
    expect(comparison.isAnyStreaming.value).toBe(true)
    second.unmount()
    for (const call of current.calls) { expect(call.signal.aborted).toBe(true); call.finish() }
    await newPending
    expect(comparison.response1.value).toBe('')
  })

  it('clears a loaded file preview on shell unmount without deleting saved browser preferences', async () => {
    const shell = mountSession()
    const code = useCodeContext()
    localStorage.setItem('aiui-settings', 'durable preference control')
    localStorage.setItem('aiui-active-conversation', 'durable conversation control')
    request.mockResolvedValue(Response.json({ content: 'private source code' }))
    await code.openFile('private.ts')
    expect(code.activeFileContent.value).toBe('private source code')
    shell.unmount()
    expect(code.activeFileContent.value).toBe('')
    expect(code.activeFile.value).toBeNull()
    expect(code.fileLoading.value).toBe(false)
    expect(localStorage.getItem('aiui-settings')).toBe('durable preference control')
    expect(localStorage.getItem('aiui-active-conversation')).toBe('durable conversation control')
  })

  it.each(['fetch', 'body'] as const)('ignores file %s completion after teardown even when transport ignores abort', async (stage) => {
    const shell = mountSession()
    const code = useCodeContext()
    const response = deferred<Response>()
    const body = deferred<{ content: string }>()
    const responseBody = Response.json({})
    vi.spyOn(responseBody, 'json').mockImplementation(() => body.promise)
    request.mockReturnValue(stage === 'fetch' ? response.promise : Promise.resolve(responseBody))
    const pending = code.openFile('late.ts')
    if (stage === 'body') await vi.waitFor(() => expect(responseBody.json).toHaveBeenCalled())
    const signal = request.mock.calls[0]![1].signal as AbortSignal
    shell.unmount()
    expect(signal.aborted).toBe(true)
    if (stage === 'fetch') response.resolve(Response.json({ content: 'late private source' }))
    else body.resolve({ content: 'late private source' })
    await pending
    expect(code.activeFileContent.value).toBe('')
    expect(code.activeFile.value).toBeNull()
    expect(code.fileError.value).toBe('')
  })

  it('does not replace cleared content with a demo fallback after an aborted request rejects', async () => {
    const shell = mountSession()
    const code = useCodeContext()
    const response = deferred<Response>()
    request.mockReturnValue(response.promise)
    const pending = code.openFile('README.md')
    shell.unmount()
    response.reject(new Error('late aborted read'))
    await pending
    expect(code.activeFileContent.value).toBe('')
  })

  it('an old file completion cannot overwrite a new session preview or clear its loading flag', async () => {
    const first = mountSession()
    const code = useCodeContext()
    const old = deferred<Response>()
    const current = deferred<Response>()
    request.mockReturnValueOnce(old.promise).mockReturnValueOnce(current.promise)
    const oldPending = code.openFile('old.ts')
    first.unmount()
    const second = mountSession()
    const newPending = code.openFile('new.ts')
    old.resolve(Response.json({ content: 'old private source' }))
    await oldPending
    expect(code.fileLoading.value).toBe(true)
    expect(code.activeFileContent.value).toBe('')
    current.resolve(Response.json({ content: 'new private source' }))
    await newPending
    expect(code.activeFileContent.value).toBe('new private source')
    second.unmount()
    expect(code.activeFileContent.value).toBe('')
  })
})
