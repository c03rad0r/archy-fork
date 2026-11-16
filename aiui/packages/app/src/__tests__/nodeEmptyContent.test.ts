import { afterEach, describe, expect, it, vi } from 'vitest'

vi.mock('@aiui/app/services/archyBridge', () => ({ archyBridge: { isInArchy: () => true } }))

import { useContentPanel } from '@aiui/app/composables/useContentPanel'

afterEach(() => useContentPanel().resetSession())

describe('empty node discovery', () => {
  it('keeps Content open for a film prompt so the explicit web alternative is reachable', () => {
    const panel = useContentPanel()
    panel.clearTurnContent('turn-1')
    panel.updatePanelFromText('No matching films on this node.', 'show me films')
    expect(panel.panelFilms.value).toEqual([])
    expect(panel.panelOpen.value).toBe(true)
    expect(panel.activeTab.value).toBe('prompt')
  })
})
