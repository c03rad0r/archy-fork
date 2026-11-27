import { afterEach, expect, it } from 'vitest'
import { __setSignedCatalogForTests, signedAppDependencies, type SignedAppCatalog } from '../curatedApps'

const pin = (image: string) => `registry.test/${image}@sha256:${'a'.repeat(64)}`
function catalog(): SignedAppCatalog {
  return {
    apps: {
      lnd: { version: '1', manifest: { app: { id: 'lnd', dependencies: [
        { app_id: 'lnd-tor' }, { storage: '1Gi' }, { app_id: 'bitcoin-core' }, 'bitcoin:archival',
      ] } } },
      'lnd-tor': { version: '1', image: pin('tor'), manifest: { app: { id: 'lnd-tor', name: 'Tor' } } },
      'bitcoin-core': { version: '1', manifest: { app: { id: 'bitcoin-core', name: 'Bitcoin Core', container: { image: pin('core') } } } },
    },
  }
}

afterEach(() => __setSignedCatalogForTests(null))

it('resolves hidden Tor and the selected Bitcoin provider in signed manifest order', () => {
  __setSignedCatalogForTests(catalog())
  expect(signedAppDependencies('lnd')).toEqual([
    { id: 'lnd-tor', title: 'Tor', dockerImage: pin('tor') },
    { id: 'bitcoin-core', title: 'Bitcoin Core', dockerImage: pin('core') },
  ])
})

it('keeps unresolved and tag-only requirements visible without an install image', () => {
  const data = catalog()
  delete data.apps['lnd-tor']
  data.apps['bitcoin-core']!.image = 'registry.test/core:latest'
  __setSignedCatalogForTests(data)
  expect(signedAppDependencies('lnd')?.map(dep => [dep.id, dep.dockerImage])).toEqual([
    ['lnd-tor', ''], ['bitcoin-core', ''],
  ])
})

it('distinguishes an unavailable manifest from a verified app with no dependencies', () => {
  expect(signedAppDependencies('lnd')).toBeUndefined()
  __setSignedCatalogForTests(catalog())
  expect(signedAppDependencies('bitcoin-core')).toEqual([])
})
