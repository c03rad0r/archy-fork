import { createPinia } from 'pinia'
import { afterEach, expect, it, vi } from 'vitest'
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call: vi.fn() } }))
import { rpcClient } from '@/api/rpc-client'
import { useHomeStatusStore } from '@/stores/homeStatus'

const sample = (used: number) => ({ cpu_usage_percent: used, mem_used_bytes: used,
  mem_total_bytes: 2048, disk_used_bytes: used, disk_total_bytes: 2048,
  uptime_secs: 60, load_avg_1: used, load_avg_5: used, load_avg_15: used })
function deferred() {
  let resolve!: (value: ReturnType<typeof sample>) => void
  let reject!: (error: Error) => void
  const promise = new Promise<ReturnType<typeof sample>>((yes, no) => { resolve = yes; reject = no })
  return { promise, resolve, reject }
}
afterEach(() => { vi.useRealTimers(); vi.clearAllMocks() })

it.each(['resolve', 'reject'] as const)('ignores superseded %s while newest request remains pending', async (outcome) => {
  const store = useHomeStatusStore(createPinia())
  vi.mocked(rpcClient.call).mockResolvedValueOnce(sample(512))
  await store.refreshSystemStats()
  const before = { ...store.stats }
  const at = store.lastSystemRefreshAt
  const old = deferred(); const latest = deferred()
  vi.mocked(rpcClient.call).mockReturnValueOnce(old.promise).mockReturnValueOnce(latest.promise)
  const oldRun = store.refreshSystemStats(); const latestRun = store.refreshSystemStats()
  if (outcome === 'resolve') old.resolve(sample(0))
  else old.reject(new Error('old rejected'))
  await oldRun
  expect(store.stats).toEqual(before)
  expect(store.lastSystemRefreshAt).toBe(at)
  expect(store.systemRefreshFailed).toBe(false)
  latest.reject(new Error('current rejected')); await latestRun
  expect(store.systemRefreshFailed).toBe(true)
  expect(store.stats).toEqual(before)
  expect(store.systemLoadState).toBe('ready')
  const retry = deferred()
  vi.mocked(rpcClient.call).mockReturnValueOnce(retry.promise)
  const retryRun = store.refreshSystemStats()
  expect(store.systemRefreshFailed).toBe(true)
  retry.resolve(sample(0)); await retryRun
  expect(store.stats.diskUsed).toBe(0)
  expect(store.systemRefreshFailed).toBe(false)
  expect(store.systemLoadState).toBe('ready')
})

it('does not erase a current failure with an old success or advance its timestamp', async () => {
  vi.useFakeTimers({ toFake: ['Date'] }); vi.setSystemTime(1000)
  const store = useHomeStatusStore(createPinia())
  vi.mocked(rpcClient.call).mockResolvedValueOnce(sample(512))
  await store.refreshSystemStats()
  const old = deferred(); const latest = deferred()
  vi.mocked(rpcClient.call).mockReturnValueOnce(old.promise).mockReturnValueOnce(latest.promise)
  const oldRun = store.refreshSystemStats(); const latestRun = store.refreshSystemStats()
  latest.reject(new Error('current rejected')); await latestRun
  vi.setSystemTime(2000)
  old.resolve(sample(0)); await oldRun
  expect(store.stats.diskUsed).toBe(512)
  expect(store.systemRefreshFailed).toBe(true)
  expect(store.lastSystemRefreshAt).toBe(1000)
})

it('preserves initial loading/error and permits an explicit successful retry', async () => {
  const store = useHomeStatusStore(createPinia())
  const old = deferred(); const latest = deferred()
  vi.mocked(rpcClient.call).mockReturnValueOnce(old.promise).mockReturnValueOnce(latest.promise)
  const oldRun = store.refreshSystemStats(); const latestRun = store.refreshSystemStats()
  old.reject(new Error('old rejected')); await oldRun
  expect(store.systemLoadState).toBe('loading')
  expect(store.systemRefreshFailed).toBe(false)
  expect(store.lastSystemRefreshAt).toBeNull()
  latest.reject(new Error('current rejected')); await latestRun
  expect(store.systemLoadState).toBe('error')
  expect(store.systemRefreshFailed).toBe(true)
  vi.mocked(rpcClient.call).mockResolvedValueOnce(sample(0))
  await store.refreshSystemStats()
  expect(store.systemLoadState).toBe('ready')
  expect(store.systemRefreshFailed).toBe(false)
  expect(store.stats.diskUsed).toBe(0)
})

it('keeps request ownership local to each Pinia store instance', async () => {
  const a = useHomeStatusStore(createPinia()); const b = useHomeStatusStore(createPinia())
  const requestA = deferred(); const requestB = deferred()
  vi.mocked(rpcClient.call).mockReturnValueOnce(requestA.promise).mockReturnValueOnce(requestB.promise)
  const runA = a.refreshSystemStats(); const runB = b.refreshSystemStats()
  requestB.resolve(sample(1024)); await runB
  requestA.resolve(sample(512)); await runA
  expect(a.stats.diskUsed).toBe(512)
  expect(b.stats.diskUsed).toBe(1024)
  expect(a.systemRefreshFailed).toBe(false)
  expect(b.systemRefreshFailed).toBe(false)
})
