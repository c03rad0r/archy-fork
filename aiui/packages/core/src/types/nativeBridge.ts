/** Narrow native assistant transport; never accepts arbitrary RPC methods. */
export type NativeCategory = 'apps' | 'system' | 'network' | 'wallet' | 'files' | 'bitcoin' | 'media' | 'search' | 'ai-local' | 'notes' | 'modify-os' | 'build-apps'
export type NativeAction = 'prepare-website' | 'install-app' | 'open-app' | 'navigate' | 'launch-app' | 'search-web' | 'read-file' | 'tail-logs'
export type NativeRequest =
  | { type: 'ready' }
  | { type: 'theme:request' }
  | { type: 'ai:setup-request'; reason?: 'funding' }
  | { type: 'context:request'; id: string; category: NativeCategory; query?: string }
  | { type: 'action:request'; id: string; action: NativeAction; params: Record<string, string> }
  | { type: 'chat:request'; id: string; text: string }
  | { type: 'content:request'; id: string; kind: 'films' | 'songs' | 'podcasts' | 'all' | 'library'; scope?: 'own' | 'peers' | 'owned' | 'films' }
export type NativeResponse =
  | { type: 'ai:provider-configured'; provider: 'auto' | 'local' | 'claude' | 'openai' | 'routstr'; model?: string; configured?: ('claude' | 'openai' | 'local')[] }
  | { type: 'chat:prefill'; text: string }
  | { type: 'context:response'; id: string; data: unknown; permitted: boolean }
  | { type: 'action:response'; id: string; success: boolean; error?: string; data?: unknown }
  | { type: 'chat:response'; id: string; success: boolean; text?: string; error?: string; surfaces?: unknown[] }
  | { type: 'content:push'; id: string; films?: unknown[]; songs?: unknown[]; podcasts?: unknown[]; images?: unknown[]; permitted?: boolean }
  | { type: 'permissions:update'; categories: string[] }
  | { type: 'theme:response'; theme: { accent: string; mode: 'dark' } }
