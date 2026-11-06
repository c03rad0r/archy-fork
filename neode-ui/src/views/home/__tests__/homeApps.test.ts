import { describe, expect, it } from 'vitest'
import { PackageState, type PackageDataEntry } from '@/types/api'
import { summariseHomeApps } from '../homeApps'

const pkg = (id: string, state: PackageDataEntry['state'] = PackageState.Running) =>
  ({ state, manifest: { id, title: id } } as PackageDataEntry)

describe('Home app counts', () => {
  it('does not present 134 raw packages as 134 running apps', () => {
    const packages = Object.fromEntries(Array.from({ length: 130 }, (_, i) => [`worker-${i}`, pkg(`worker-${i}`)]))
    for (const id of ['filebrowser', 'immich', 'lnd', 'jellyfin']) packages[id] = pkg(id)
    expect(Object.keys(packages)).toHaveLength(134)
    expect(summariseHomeApps(packages)).toMatchObject({ installed: 4, running: 4 })
  })

  it('counts stopped apps but excludes installing placeholders and stack aliases', () => {
    expect(summariseHomeApps({
      'btcpay-server': pkg('btcpay-server'), btcpay: pkg('btcpay'),
      mempool: pkg('mempool'), 'mempool-web': pkg('mempool-web'),
      filebrowser: pkg('filebrowser', PackageState.Stopped),
      jellyfin: pkg('jellyfin', PackageState.Installing),
      'immich_postgres': pkg('immich_postgres'),
    })).toMatchObject({ installed: 3, running: 2 })
  })

  it('shows zero for an empty package inventory', () => {
    expect(summariseHomeApps({})).toEqual({ entries: [], installed: 0, running: 0 })
  })
})
