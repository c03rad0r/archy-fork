import {beforeEach,afterEach,it,expect,vi} from 'vitest'
import {createPinia,setActivePinia,disposePinia} from 'pinia'
import {useAuthStore} from '@/stores/auth'
import {rpcClient} from '@/api/rpc-client'
import {clearAppLaunchPolicy,resumeAppLaunchPolicy,ensureAppLaunchPolicy} from '../discover/curatedApps'
vi.mock('@/api/rpc-client',()=>({rpcClient:{login:vi.fn(async()=>({})),loginTotp:vi.fn(async()=>({})),logout:vi.fn(async()=>{}),call:vi.fn(async()=>({}))}}))
vi.mock('@/stores/sync',()=>({useSyncStore:()=>({initializeData:async()=>{},connectWebSocket:async()=>{},resetOnLogout:()=>{}})}))
vi.mock('@/stores/resources',()=>({useResourcesStore:()=>({clearAll:()=>{}})}))
vi.mock('@/composables/useAudioPlayer',()=>({useAudioPlayer:()=>({stop:()=>{}})}))
let pinia:ReturnType<typeof createPinia>,auth:ReturnType<typeof useAuthStore>
function deferred(){let resolve!:(v?:any)=>void;const promise=new Promise<any>(r=>{resolve=r});return {promise,resolve}}
beforeEach(()=>{vi.resetAllMocks();localStorage.clear();pinia=createPinia();setActivePinia(pinia);auth=useAuthStore();clearAppLaunchPolicy();resumeAppLaunchPolicy();vi.stubGlobal('fetch',vi.fn(async()=>({ok:true,json:async()=>({apps:{}})})))})
afterEach(()=>{clearAppLaunchPolicy();resumeAppLaunchPolicy();disposePinia(pinia);vi.unstubAllGlobals()})
it('keeps admission closed until every concurrent logout settles',async()=>{
 const a=deferred(),b=deferred();vi.mocked(rpcClient.logout).mockReturnValueOnce(a.promise).mockReturnValueOnce(b.promise)
 const first=auth.logout(),second=auth.logout();b.resolve();await second
 await expect(auth.login('fixture')).rejects.toThrow('Logout pending');expect(await ensureAppLaunchPolicy()).toBe(false)
 a.resolve();await first;await auth.login('fixture');expect(auth.sessionClosed).toBe(false);expect(await ensureAppLaunchPolicy()).toBe(true)
})
it('rejects old password completion after fresh authenticated reopening',async()=>{
 const old=deferred();vi.mocked(rpcClient.login).mockReturnValueOnce(old.promise);const pending=auth.login('old');await auth.logout();await auth.login('fresh')
 old.resolve({requires_totp:true});await expect(pending).rejects.toThrow();expect(auth.sessionClosed).toBe(false);expect(auth.isAuthenticated).toBe(true)
})
it('does not let old TOTP verification consume a new post-logout challenge',async()=>{
 vi.mocked(rpcClient.login).mockResolvedValue({requires_totp:true});await auth.login('old')
 const old=deferred();vi.mocked(rpcClient.loginTotp).mockReturnValueOnce(old.promise)
 // Store now captures the originating attempt before invoking the verification RPC.
 const pending=auth.completeLoginAfterTotp(() => rpcClient.loginTotp('fixture-code')).then(()=> 'accepted',()=> 'rejected')
 await auth.logout();await auth.login('fresh-partial')
 expect(auth.sessionClosed).toBe(true);expect(await ensureAppLaunchPolicy()).toBe(false)
 old.resolve({});expect(await pending).toBe('rejected')
 expect(auth.sessionClosed).toBe(true)
 expect(auth.isAuthenticated).toBe(false)
 expect(await ensureAppLaunchPolicy()).toBe(false)
})
it('does not let an older password response replace the current challenge',async()=>{
 await auth.logout()
 const old=deferred();vi.mocked(rpcClient.login).mockReturnValueOnce(old.promise).mockResolvedValueOnce({requires_totp:true})
 const older=auth.login('old').then(()=> 'accepted',()=> 'rejected')
 await auth.login('fresh')
 const verification=deferred();const current=auth.completeLoginAfterTotp(()=>verification.promise)
 old.resolve({requires_totp:true});expect(await older).toBe('rejected')
 verification.resolve({});await current
 expect(auth.isAuthenticated).toBe(true);expect(await ensureAppLaunchPolicy()).toBe(true)
})
it('rejects same-session replacement without consuming its challenge',async()=>{
 await auth.logout();vi.mocked(rpcClient.login).mockResolvedValue({requires_totp:true});await auth.login('old')
 const old=deferred();const pending=auth.completeLoginAfterTotp(()=>old.promise).then(()=> 'accepted',()=> 'rejected')
 await auth.login('new');old.resolve({});expect(await pending).toBe('rejected')
 expect(auth.sessionClosed).toBe(true);expect(await ensureAppLaunchPolicy()).toBe(false)
 await auth.completeLoginAfterTotp(async()=>({}));expect(auth.isAuthenticated).toBe(true)
})
it('preserves a fresh authenticated session when old verification resolves',async()=>{
 vi.mocked(rpcClient.login).mockResolvedValueOnce({requires_totp:true});await auth.login('old')
 const old=deferred();const pending=auth.completeLoginAfterTotp(()=>old.promise).then(()=> 'accepted',()=> 'rejected')
 await auth.logout();await auth.login('fresh');old.resolve({});expect(await pending).toBe('rejected')
 expect(auth.isAuthenticated).toBe(true);expect(auth.sessionClosed).toBe(false);expect(await ensureAppLaunchPolicy()).toBe(true)
})
it('retains challenge after verification denial but consumes successful verification only once',async()=>{
 await auth.logout();vi.mocked(rpcClient.login).mockResolvedValueOnce({requires_totp:true});await auth.login('fresh')
 await expect(auth.completeLoginAfterTotp(async()=>{throw Error('denied')})).rejects.toThrow('denied')
 expect(auth.sessionClosed).toBe(true);expect(await ensureAppLaunchPolicy()).toBe(false)
 const old=deferred();const duplicate=auth.completeLoginAfterTotp(()=>old.promise).then(()=> 'accepted',()=> 'rejected')
 await auth.completeLoginAfterTotp(async()=>({}));old.resolve({});expect(await duplicate).toBe('rejected')
 const verify=vi.fn(async()=>({}));await expect(auth.completeLoginAfterTotp(verify)).rejects.toThrow('No current TOTP login');expect(verify).not.toHaveBeenCalled()
 expect(auth.isAuthenticated).toBe(true);expect(await ensureAppLaunchPolicy()).toBe(true)
})
