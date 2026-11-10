import { beforeEach, describe, expect, it, vi } from 'vitest'

const vault = vi.hoisted(() => ({ get: vi.fn(), store: vi.fn(), remove: vi.fn() }))
vi.mock('@aiui/app/utils/key-vault', () => ({ getApiKey: vault.get, storeApiKey: vault.store, deleteApiKey: vault.remove }))
import { lockNWC, useNWC } from '../useNWC'

const connection = 'nostr+walletconnect://wallet-public-key?relay=wss://relay.example&secret=private-fixture-secret'
const tick = () => new Promise<void>(resolve => queueMicrotask(resolve))

beforeEach(() => {
  lockNWC()
  vi.resetAllMocks()
  vault.get.mockResolvedValue(null)
  vault.store.mockResolvedValue(undefined)
})

describe('NWC native session lock', () => {
  it('clears decrypted state without deleting the persisted connection and permits a later unlock', async () => {
    const wallet = useNWC()
    await expect(wallet.connect(connection)).resolves.toBe(true)
    expect(wallet.connectionString.value).toBe(connection)
    expect(vault.store).toHaveBeenCalledWith('nwc', connection)
    wallet.balance.value = 42
    lockNWC()
    expect(wallet.connectionString.value).toBeNull()
    expect(wallet.isConnected.value).toBe(false)
    expect(wallet.balance.value).toBeNull()
    expect(vault.remove).not.toHaveBeenCalled()
    vault.get.mockResolvedValue(connection)
    useNWC()
    await tick()
    expect(wallet.connectionString.value).toBe(connection)
    expect(wallet.isConnected.value).toBe(true)
  })

  it('does not repopulate the cache when an earlier vault read resolves after teardown', async () => {
    let finish!: (value: string) => void
    vault.get.mockReturnValue(new Promise<string>(resolve => { finish = resolve }))
    const wallet = useNWC()
    lockNWC()
    finish(connection)
    await tick()
    expect(wallet.connectionString.value).toBeNull()
    expect(wallet.isConnected.value).toBe(false)
    expect(vault.remove).not.toHaveBeenCalled()
  })

  it('does not repopulate the cache when an authorized save completes after teardown', async () => {
    let finish!: () => void
    vault.store.mockReturnValue(new Promise<void>(resolve => { finish = resolve }))
    const wallet = useNWC()
    const pending = wallet.connect(connection)
    lockNWC()
    finish()
    await expect(pending).resolves.toBe(false)
    expect(wallet.connectionString.value).toBeNull()
    expect(wallet.isConnected.value).toBe(false)
    expect(vault.store).toHaveBeenCalledWith('nwc', connection)
    expect(vault.remove).not.toHaveBeenCalled()
  })

  it('does not mark malformed persisted connection data connected', async () => {
    vault.get.mockResolvedValue('invalid connection')
    const wallet = useNWC()
    await tick()
    expect(wallet.connectionString.value).toBeNull()
    expect(wallet.isConnected.value).toBe(false)
  })
})
