/**
 * Format release versions, build identities and channel labels for display.
 *
 * Version strings reach the UI from several sources — manifests (bare like
 * "1.7.96"), node/federation state and the update RPC (sometimes already
 * "v1.7.96"). Templates used to hard-code a `v` prefix (`v{{ version }}`),
 * which produced "vv1.7.96" whenever the source already carried a "v". Release versions
 * normalize both shapes to a single "v"; digests and channels get readable labels.
 */
export function displayVersion(v?: string | null): string {
  if (v === null || v === undefined) return ''
  const bare = String(v).trim().replace(/^v+/i, '')
  // Only the explicitly marked UAT build gets the operator's deployment label.
  // The eventual 2.0.0-alpha release keeps the normal semantic-version display.
  if (bare === '2.0.0-alpha+uat') return '2.0-alpha-UAT'
  if (/^(?:sha256:)?[a-f0-9]{64}$/i.test(bare)) return `Build ${bare.replace(/^sha256:/i, '').slice(0, 12)}`
  if (/^(latest|stable|main|release|local)$/i.test(bare)) return bare.charAt(0).toUpperCase() + bare.slice(1).toLowerCase()
  return bare ? `v${bare}` : ''
}

// Exposed globally as `$ver` (see main.ts) so templates can normalize version
// labels without a per-file import.
declare module 'vue' {
  interface ComponentCustomProperties {
    $ver: (v?: string | null) => string
  }
}
