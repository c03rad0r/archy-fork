import { afterEach, describe, expect, it, vi } from 'vitest'
import { appOrigin, appPortIsGateFronted, matchPageScheme, resolveAppUrl } from '../appSessionConfig'
import { __setSignedCatalogForTests } from '../../discover/curatedApps'

// An HTTPS dashboard cannot embed an HTTP app frame — browsers block it as
// mixed content — so the app origin has to follow the page's scheme. Plain-HTTP
// nodes must be completely unaffected, which is what most of these pin.

function setLocation(protocol: string, hostname: string) {
  Object.defineProperty(window, 'location', {
    value: { protocol, hostname },
    writable: true,
    configurable: true,
  })
}

afterEach(() => {
  vi.unstubAllGlobals()
  __setSignedCatalogForTests(null)
})

describe('appOrigin', () => {
  it('stays on http for an http dashboard', () => {
    setLocation('http:', 'test-node.local')
    expect(appOrigin(8334)).toBe('http://test-node.local:8334')
  })

  it('follows an https dashboard onto the app port', () => {
    setLocation('https:', 'test-node.local')
    expect(appOrigin(8334)).toBe('https://test-node.local:8334')
  })

  it('keeps the hostname the user actually typed, not a fixed name', () => {
    setLocation('https:', '100.64.0.5')
    expect(appOrigin(3000)).toBe('https://100.64.0.5:3000')
  })
})

describe('matchPageScheme', () => {
  it('leaves backend-reported http URLs alone on an http page', () => {
    setLocation('http:', 'node')
    expect(matchPageScheme('http://node:8080/app')).toBe('http://node:8080/app')
  })

  it('upgrades a backend-reported http URL on an https page', () => {
    setLocation('https:', 'node')
    expect(matchPageScheme('http://node:8080/app')).toBe('https://node:8080/app')
  })

  it('does not touch anything but the scheme', () => {
    setLocation('https:', 'node')
    expect(matchPageScheme('http://node:8080/a/b?c=1#d')).toBe('https://node:8080/a/b?c=1#d')
  })

  it('leaves an already-https URL untouched', () => {
    setLocation('https:', 'node')
    expect(matchPageScheme('https://node:8080/app')).toBe('https://node:8080/app')
  })
})

// A sideloaded app is not in the signed catalogue, so the daemon reports the
// auth its installed manifest declares for the launch port (`lan-port-auth`).
describe('daemon-reported port auth', () => {
  const RUNTIME = 'http://localhost:8095'

  it('treats a reported gated or open port as gate-fronted', () => {
    expect(appPortIsGateFronted('sideloaded', 8095, 'gated')).toBe(true)
    expect(appPortIsGateFronted('sideloaded', 8095, 'open')).toBe(true)
  })

  it('does not treat other or missing reports as gate-fronted', () => {
    expect(appPortIsGateFronted('sideloaded', 8095)).toBe(false)
    expect(appPortIsGateFronted('sideloaded', 8095, null)).toBe(false)
    expect(appPortIsGateFronted('sideloaded', 8095, 'none')).toBe(false)
    expect(appPortIsGateFronted('sideloaded', 8095, 'local')).toBe(false)
    expect(appPortIsGateFronted('sideloaded', 8095, 'session')).toBe(false)
  })

  it('frames a sideloaded gated app over https on an https dashboard', () => {
    setLocation('https:', 'test-node.local')
    expect(resolveAppUrl('sideloaded', undefined, RUNTIME, 'gated')).toBe('https://test-node.local:8095')
  })

  it('leaves the frame on http on an http dashboard', () => {
    setLocation('http:', 'test-node.local')
    expect(resolveAppUrl('sideloaded', undefined, RUNTIME, 'gated')).toBe('http://test-node.local:8095')
  })

  it('leaves an app without a gated report on http over an https dashboard', () => {
    setLocation('https:', 'test-node.local')
    expect(resolveAppUrl('sideloaded', undefined, RUNTIME)).toBe('http://test-node.local:8095')
    expect(resolveAppUrl('sideloaded', undefined, RUNTIME, 'none')).toBe('http://test-node.local:8095')
  })

  it('lets the signed catalogue win over the report', () => {
    __setSignedCatalogForTests({
      apps: {
        listed: {
          version: '1.0.0',
          manifest: { app: { id: 'listed', ports: [{ host: 8095, container: 80, auth: 'none' }] } },
        },
      },
    })
    setLocation('https:', 'test-node.local')
    expect(resolveAppUrl('listed', undefined, RUNTIME, 'gated')).toBe('http://test-node.local:8095')
  })
})
