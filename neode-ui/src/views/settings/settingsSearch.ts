import type { SettingsTab } from './settingsTabs'
export interface SettingsSearchEntry { id: string; tab: SettingsTab; title: string; keywords: string }
export const SETTINGS_SEARCH: SettingsSearchEntry[] = [
  { id: 'node', tab: 'general', title: 'Node details, access and identity', keywords: 'name hostname version address ip onion tor uptime server did npub nostr public key copy https http microphone camera local network session status' },
  { id: 'interface', tab: 'general', title: 'Interface', keywords: 'mode easy pro animations reduced motion appearance theme' },
  { id: 'display', tab: 'general', title: 'Display', keywords: 'kiosk tv screen monitor resolution scaling rotation idle sleep brightness' },
  { id: 'graphics', tab: 'general', title: 'Graphics', keywords: 'kiosk gpu rendering hardware acceleration compatibility quality performance' },
  { id: 'account', tab: 'security', title: 'Sign-in and sessions', keywords: 'password change set two factor authentication 2fa authenticator login signers hardware session timeout inactivity day expiry sign out spending funds reauthentication' },
  { id: 'location', tab: 'security', title: 'Location sharing', keywords: 'privacy gps position latitude longitude mesh discover map' },
  { id: 'telemetry', tab: 'security', title: 'Telemetry', keywords: 'analytics statistics anonymous diagnostic reporting privacy' },
  { id: 'certificate', tab: 'security', title: 'Node certificate', keywords: 'https ssl tls browser trust download install security connection' },
  { id: 'lightning', tab: 'security', title: 'Lightning credentials', keywords: 'bitcoin btc lnd cln macaroon rune access wallet rotate revoke token' },
  { id: 'claude', tab: 'ai', title: 'Claude authentication', keywords: 'anthropic api key oauth login model provider' },
  { id: 'budget', tab: 'ai', title: 'Routstr AI budget', keywords: 'allowance sats spending limit balance ecash tokens payments' },
  { id: 'ai-mesh', tab: 'ai', title: 'AI over the mesh', keywords: 'routstr models inference buy sell server ollama connection pricing provider peers' },
  { id: 'ai-data', tab: 'ai', title: 'AI data access', keywords: 'permissions privacy assistant context files conversations read sharing' },
  { id: 'updates', tab: 'system', title: 'System updates', keywords: 'current application check update version release channel alpha beta stable rollback recovery os firmware' },
  { id: 'registries', tab: 'system', title: 'App registries', keywords: 'store sources catalog repository packages install apps' },
  { id: 'backup', tab: 'system', title: 'Backup and recovery', keywords: 'seed phrase words restore export import download verify encrypted passphrase usb lightning channels' },
  { id: 'ssh', tab: 'system', title: 'SSH access', keywords: 'remote terminal password login public key keys fingerprint owner mesh peers allowed sources command port 22' },
  { id: 'webhooks', tab: 'system', title: 'Webhook notifications', keywords: 'url secret events alerts crash container update available disk space warning backup complete test' },
  { id: 'maintenance', tab: 'system', title: 'Node maintenance', keywords: 'network diagnostics reboot restart shutdown power factory reset erase delete' },
  { id: 'feedback', tab: 'help', title: 'Send beta feedback', keywords: 'help support signal community group qr report issue bug diagnostics private review screenshot publish' },
]
export function searchSettings(query: string) {
  const words = query.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean)
  return words.length ? SETTINGS_SEARCH.filter(item => words.every(word => `${item.title} ${item.tab} ${item.keywords}`.toLocaleLowerCase().includes(word))) : []
}
