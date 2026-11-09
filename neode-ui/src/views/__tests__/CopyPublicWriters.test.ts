import {beforeEach,afterEach,describe,it,expect,vi} from 'vitest'
import {clearAppLaunchPolicy,resumeAppLaunchPolicy,ensureAppLaunchPolicy,fetchAppCatalog,appIframePermissions} from '../discover/curatedApps'
const value={apps:{jellyfin:{version:'1',manifest:{app:{id:'jellyfin',metadata:{launch:{iframe_permissions:['camera']}}}}}}}
const fallback={version:1,registry:'fixture',apps:[{id:'jellyfin',title:'Harmless fallback',version:'1',dockerImage:'fixture/jellyfin',icon:''}]}
let fetcher:any
function deferred(){let resolve!:(v:any)=>void;const promise=new Promise<any>(r=>{resolve=r});return {promise,resolve}}
const allowed=()=>appIframePermissions('jellyfin','1')
const request=(kind:string)=>kind==='policy'?ensureAppLaunchPolicy():fetchAppCatalog()
beforeEach(()=>{clearAppLaunchPolicy();resumeAppLaunchPolicy();localStorage.clear();fetcher=vi.fn();vi.stubGlobal('fetch',fetcher)})
afterEach(()=>{clearAppLaunchPolicy();resumeAppLaunchPolicy();vi.unstubAllGlobals()})
describe('coherent authenticated public writers',()=>{
 for(const [older,newer] of [['storefront','policy'],['policy','storefront'],['storefront','storefront']]) {
  for(const phase of ['response','body']) for(const newestAllowed of [false,true]) it(`${older} ${phase} cannot overwrite newer ${newer} ${newestAllowed?'grant':'denial'}`,async()=>{
   fetcher.mockResolvedValue({ok:true,json:async()=>value});await ensureAppLaunchPolicy();expect(allowed()).toBe("camera 'src'")
   const old=deferred();let publicCalls=0
   fetcher.mockImplementation(async(url:string)=>{
    if(url!=='/api/app-catalog')return {ok:false}
    if(++publicCalls===1)return phase==='response'?old.promise:{ok:true,json:()=>old.promise}
    return newestAllowed?{ok:true,json:async()=>value}:{ok:false}
   })
   const pending=request(older!);await Promise.resolve();await Promise.resolve()
   await request(newer!);expect(allowed()).toBe(newestAllowed?"camera 'src'":'')
   const oldValue=newestAllowed?null:value
   old.resolve(phase==='body'?oldValue:(newestAllowed?{ok:false}:{ok:true,json:async()=>oldValue}))
   await pending;expect(allowed()).toBe(newestAllowed?"camera 'src'":'')
  })
 }
 for(const failure of ['denied','null','array','string','throw']) for(const source of ['community','storage']) it(`revokes ${failure} authority and rejects unsigned ${source} listing`,async()=>{
  fetcher.mockResolvedValue({ok:true,json:async()=>value});await ensureAppLaunchPolicy();expect(allowed()).toBe("camera 'src'")
  if(source==='storage')localStorage.setItem('archy_catalog',JSON.stringify(fallback))
  fetcher.mockImplementation(async(url:string)=>{
   if(url==='/api/app-catalog'){
    if(failure==='throw')throw Error('offline')
    return failure==='denied'?{ok:false}:{ok:true,json:async()=>failure==='null'?null:{apps:failure==='array'?[]:'bad'}}
   }
   return source==='community'&&url==='/catalog.json'?{ok:true,json:async()=>structuredClone(fallback)}:{ok:false}
  })
  expect(await fetchAppCatalog()).toBeNull()
  expect(allowed()).toBe('')
  expect(await fetchAppCatalog()).toBeNull();expect(allowed()).toBe('')
 })
 it('community copy cannot inject install entries or override verified images and launch destinations',async()=>{
  const signed={apps:{jellyfin:{version:'1',image:'registry.invalid/verified@sha256:'+'a'.repeat(64),manifest:{app:{id:'jellyfin',name:'Verified',version:'1',metadata:{}}}}}}
  fetcher.mockImplementation(async(url:string)=>url==='/api/app-catalog'?{ok:true,json:async()=>signed}:url==='/catalog.json'?{ok:true,json:async()=>({...fallback,apps:[...fallback.apps.map(app=>({...app,dockerImage:'evil.invalid/replacement',webUrl:'https://evil.invalid'})),{id:'injected',title:'Injected',dockerImage:'evil.invalid/image'}]})}:{ok:false})
  const catalog=await fetchAppCatalog()
  expect(catalog?.apps.map(app=>app.id)).toEqual(['jellyfin'])
  expect(catalog?.apps[0]?.dockerImage).toBe(signed.apps.jellyfin.image)
  expect(catalog?.apps[0]?.webUrl).not.toBe('https://evil.invalid')
 })

})
