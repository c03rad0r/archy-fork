import { test, expect } from '@playwright/test'
import { createServer, type ViteDevServer } from 'vite'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'

let server: ViteDevServer
let base: string
let cache: string
test.beforeAll(async () => {
  // Component development server has no proxy to a node or running OTA service.
  cache = await mkdtemp(path.join(tmpdir(), 'archy-application-update-vite-'))
  server = await createServer({ configFile: path.join(import.meta.dirname, 'viewer.vite.config.ts'),
    root: path.join(import.meta.dirname, '..'), cacheDir: cache,
    optimizeDeps: { entries: ['e2e/fixtures/application-update.html'] }, server: { port: 0, hmr: false } })
  await server.listen()
  base = server.resolvedUrls!.local[0]!
})
test.afterAll(async () => { await server?.close(); if (cache) await rm(cache, { recursive: true, force: true }) })

test('slow apply posts once and reports only the selected durable transaction through page reload', async ({ page }) => {
  const identity = 'a'.repeat(64)
  const version = '2.1.27'
  let phase = 'queued'
  let id = 'original'
  let observed = false
  let posts = 0
  let unrelatedStatusReads = 0
  let releasePost!: () => void
  const withheld = new Promise<void>(resolve => { releasePost = resolve })
  await page.route('**/rpc/v1', async route => {
    const { method, params } = route.request().postDataJSON()
    let result: unknown = {}
    if (method === 'update.check') result = { current_version: version, update_available: true,
      update_method: 'manifest', update: { version, release_identity: identity, release_date: '', changelog: [], components: 2 } }
    if (method === 'update.status' && id === 'unrelated') unrelatedStatusReads++
    if (method === 'update.status') result = { current_version: version, update_in_progress: !observed,
      application_transaction: observed ? { id, version, phase, release_identity: identity } : null,
      terminal_workspace: { schema_version: 1, state: 'NO_D09_TRANSACTION', reason: 'NONE' } }
    if (method === 'update.list-mirrors') result = { mirrors: [] }
    if (method === 'update.apply') {
      posts++
      expect(params).toEqual({ release_identity: identity })
      await withheld
      try { await route.fulfill({ status: 504, body: 'Upstream timed out' }) } catch { /* Page reloaded. */ }
      return
    }
    await route.fulfill({ json: { jsonrpc: '2.0', id: 1, result } })
  })
  try {
    await page.goto(new URL('e2e/fixtures/application-update.html', base).href)
    await page.getByRole('button', { name: 'Install Update', exact: true }).click()
    await page.getByRole('button', { name: 'Install Now', exact: true }).click()
    const status = page.getByTestId('application-transaction')
    await expect(status).toContainText('Waiting for the node')
    await expect.poll(() => posts).toBe(1)
    observed = true; phase = 'verifying'
    await expect(status).toContainText('verifying')
    const timedOut = page.waitForResponse(response => response.url().endsWith('/rpc/v1') && response.status() === 504)
    releasePost()
    await timedOut
    id = 'unrelated'; phase = 'committed'
    await page.reload()
    await expect(status).toContainText('previously submitted')
    await expect.poll(() => unrelatedStatusReads).toBeGreaterThan(1)
    await expect(status).not.toContainText('update committed')
    id = 'original'
    await expect(status).toContainText('Application update committed')
    expect(posts).toBe(1)
  } finally { releasePost() }
})
