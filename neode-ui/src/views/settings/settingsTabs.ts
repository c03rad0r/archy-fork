export const SETTINGS_TABS = [
  { id: 'general', label: 'General' },
  { id: 'security', label: 'Security' },
  { id: 'ai', label: 'AI' },
  { id: 'system', label: 'System' },
] as const
export function settingsTab(tab: unknown) {
  return SETTINGS_TABS.find(item => item.id === tab)?.id || 'general'
}

export type SettingsTab = typeof SETTINGS_TABS[number]['id']
