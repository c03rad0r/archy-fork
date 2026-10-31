import {beforeEach,afterEach,describe,it,expect,vi} from 'vitest'
import {createPinia,setActivePinia,disposePinia} from 'pinia'
import {useAuthStore} from '@/stores/auth'
import {rpcClient} from '@/api/rpc-client'
import {clearAppLaunchPolicy,resumeAppLaunchPolicy,ensureAppLaunchPolicy,ensureNodeAppAvailable,fetchAppCatalog,appIframePermissions} from '../discover/curatedApps'
vi.mock('@/api/rpc-client',()=>({rpcClient:{login:vi.fn(async()=>({})),logout:vi.fn(async()=>{}),call:vi.fn(async()=>({}))}}))
vi.mock('@/stores/sync',()=>({useSyncStore:()=>({initializeData:async()=>{},connectWebSocket:async()=>{},resetOnLogout:()=>{}})}))
vi.mock('@/stores/resources',()=>({useResourcesStore:()=>({clearAll:()=>{}})}))
vi.mock('@/composables/useAudioPlayer',()=>({useAudioPlayer:()=>({stop:()=>{}})}))
let pinia:ReturnType<typeof createPinia>, auth:ReturnType<typeof useAuthStore>, fetcher:any
const entry=(id:string)=>({version:'1',manifest:{app:{id,metadata:{launch:{iframe_permissions:['camera']}}}}})
function deferred(){let resolve!:(v?:any)=>void;const promise=new Promise<any>(r=>{resolve=r});return {promise,resolve}}
beforeEach(()=>{
 vi.resetAllMocks();localStorage.clear();pinia=createPinia();setActivePinia(pinia);auth=useAuthStore();clearAppLaunchPolicy();resumeAppLaunchPolicy()
 fetcher=vi.fn(async(url:string)=>({ok:true,json:async()=>url==='/api/node-app-catalog'?{scope:'single-node-demo',expires_at:new Date(Date.now()+60000).toISOString(),apps:{'node-demo-test':entry('node-demo-test')}}:{apps:{test:entry('test')}}}));vi.stubGlobal('fetch',fetcher)
})
afterEach(()=>{clearAppLaunchPolicy();resumeAppLaunchPolicy();disposePinia(pinia);vi.unstubAllGlobals()})
describe('authenticated admission interval',()=>{
 it('rejects stale TOTP completion after logout',async()=>{
  vi.mocked(rpcClient.login).mockResolvedValueOnce({requires_totp:true});await auth.login('fixture')
  await auth.logout();await expect(auth.completeLoginAfterTotp(async () => ({}))).rejects.toThrow()
  expect(await ensureAppLaunchPolicy()).toBe(false)
 })
 for(const reopen of ['login','totp','session']) it('reopens only after fresh '+reopen,async()=>{
  await auth.logout();expect(await ensureAppLaunchPolicy()).toBe(false)
  expect(auth.sessionClosed).toBe(true)
  expect(await ensureNodeAppAvailable('node-demo-test')).toBe(false);expect(await fetchAppCatalog()).toBeNull();expect(fetcher).not.toHaveBeenCalled()
  if(reopen==='login')await auth.login('fixture')
  if(reopen==='totp'){
   vi.mocked(rpcClient.login).mockResolvedValueOnce({requires_totp:true});await auth.login('fixture')
   await auth.completeLoginAfterTotp(async () => ({}))
  }
  if(reopen==='session')expect(await auth.checkSession({allowCookieWithoutLocalMarker:true,bootstrapDashboard:false})).toBe(true)
  expect(auth.sessionClosed).toBe(false)
  expect(await ensureAppLaunchPolicy()).toBe(true);expect(await ensureNodeAppAvailable('node-demo-test')).toBe(true);expect(appIframePermissions('test','1')).toBe("camera 'src'")
 })
 it('rejects authentication attempts during logout and late pre-logout authentication',async()=>{
  const old=deferred();vi.mocked(rpcClient.login).mockReturnValueOnce(old.promise)
  const oldLogin=auth.login('fixture');const end=deferred();vi.mocked(rpcClient.logout).mockReturnValueOnce(end.promise)
  const ending=auth.logout()
  await expect(auth.login('fixture')).rejects.toThrow()
  await expect(auth.completeLoginAfterTotp(async () => ({}))).rejects.toThrow()
  expect(await auth.checkSession({allowCookieWithoutLocalMarker:true,bootstrapDashboard:false})).toBe(false)
  old.resolve({});await expect(oldLogin).rejects.toThrow()
  expect(await ensureAppLaunchPolicy()).toBe(false);expect(fetcher).not.toHaveBeenCalled()
  end.resolve();await ending;expect(await ensureAppLaunchPolicy()).toBe(false)
  await auth.login('fixture');expect(await ensureAppLaunchPolicy()).toBe(true)
 })
 it('does not reopen from a session check begun before logout',async()=>{
  const old=deferred();vi.mocked(rpcClient.call).mockReturnValueOnce(old.promise)
  const checking=auth.checkSession({allowCookieWithoutLocalMarker:true,bootstrapDashboard:false})
  await auth.logout();old.resolve({});expect(await checking).toBe(false)
  expect(auth.isAuthenticated).toBe(false);expect(await ensureAppLaunchPolicy()).toBe(false)
 })
 it('keeps admission closed after failed login or partial TOTP login',async()=>{
  await auth.logout();vi.mocked(rpcClient.login).mockRejectedValueOnce(Error('denied'))
  await expect(auth.login('fixture')).rejects.toThrow('denied');expect(await ensureAppLaunchPolicy()).toBe(false)
  vi.mocked(rpcClient.login).mockResolvedValueOnce({requires_totp:true});expect(await auth.login('fixture')).toEqual({requires_totp:true});expect(await ensureAppLaunchPolicy()).toBe(false)
 })
})
