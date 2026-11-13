import {mount, flushPromises, type VueWrapper} from '@vue/test-utils'
import {nextTick, ref, defineComponent, shallowRef} from 'vue'
import {createPinia, setActivePinia, disposePinia} from 'pinia'
import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest'
import AppSession from '../AppSession.vue'
import {clearAppLaunchPolicy, resumeAppLaunchPolicy} from '../discover/curatedApps'
import {useAppStore} from '@/stores/app'
import {useCompanionVideoPip} from '@/composables/useCompanionVideoPip'
import {__setSignedCatalogForTests, ensureNodeAppAvailable, ensureAppLaunchPolicy, fetchAppCatalog, appIframePermissions} from '../discover/curatedApps'

// Only transport and unrelated UI/consent services are substituted. AppSession,
// AppSessionFrame, resolver, app/auth/sync/server stores and both PiP providers
// are real imported modules. No network, browser or native process is used.
vi.mock('vue-router',()=>({useRoute:()=>({params:{appId:'fixture-video'},query:{}}),useRouter:()=>({replace:vi.fn(async()=>{}),push:vi.fn(async()=>{})})}))
vi.mock('@/api/rpc-client',()=>({rpcClient:{logout:vi.fn(async()=>{}),call:vi.fn(async()=>{throw Error('unexpected RPC')})}}))
vi.mock('@/api/websocket',()=>({wsClient:{disconnect:vi.fn(),onDisconnect:vi.fn(),onReconnect:vi.fn()},applyDataPatch:vi.fn()}))
vi.mock('@/composables/useAudioPlayer',()=>({useAudioPlayer:()=>({stop:vi.fn(),releaseExternal:vi.fn(),setExternalVisible:vi.fn(),detachExternal:vi.fn(),updateExternal:vi.fn()})}))
vi.mock('@/composables/useMediaRegistrationBridge',()=>({useMediaRegistrationBridge:()=>({request:ref(null),quote:ref(null),phase:ref('idle'),progress:ref(null),error:ref(''),isBusy:()=>false,cancel:vi.fn(),dispose:vi.fn(),handle:vi.fn()})}))
vi.mock('@/composables/useRentalPurchaseBridge',()=>({useRentalPurchaseBridge:()=>({request:ref(null),quote:ref(null),phase:ref('idle'),progress:ref(null),error:ref(''),paymentMethod:ref('cashu'),feeLimit:ref('0'),selectionLocked:ref(false),externalCheckRequested:ref(false),externalCheckInFlight:ref(false),selectMethod:vi.fn(),changeExternalMethod:vi.fn(),checkExternalPayment:vi.fn(),setFeeLimit:vi.fn(),cancelUnpaid:vi.fn(),review:vi.fn(),approve:vi.fn(),isBusy:()=>false,cancel:vi.fn(),dispose:vi.fn(),handle:vi.fn()})}))
vi.mock('../appSession/useAppIdentity',()=>({useAppIdentity:()=>({onIframeLoadIdentity:vi.fn(),getStoredIdentity:vi.fn(),clearRememberedIdentity:vi.fn()})}))
vi.mock('../appSession/useNostrBridge',()=>({useNostrBridge:()=>({showConsent:ref(false),consentRequest:ref(null),consentPhase:ref('review'),consentError:ref(''),cancelPending:vi.fn(),dispose:vi.fn()})}))
vi.mock('@/composables/useElectrsSync',()=>({useElectrsSync:()=>({status:ref(null),syncing:ref(false),start:vi.fn(),stop:vi.fn()})}))


let wrapper:VueWrapper|undefined, pinia:ReturnType<typeof createPinia>, store:ReturnType<typeof useAppStore>
let calls:any[], bridge:any, fetcher:any
const id='fixture-video'
function entry(key=id){return {version:'1',manifest:{app:{id:key,metadata:{launch:{iframe_permissions:['camera','picture-in-picture','fullscreen','clipboard-read','camera *'],video_pip:'archipelago-video-v1',requires_host_frame:true}}}}}}
function install(key=id){store.data={'package-data':{[key]:{manifest:{version:'1',title:'Fixture'},state:'running',installed:{'interface-addresses':{main:{'lan-address':'https://video.example/'}}}}}} as any}
async function settle(){await flushPromises();await nextTick()}
async function mounted(key=id){install(key);wrapper=mount(AppSession,{attachTo:document.body,props:{appIdProp:key},global:{plugins:[pinia],stubs:{AppSessionHeader:true,MobileGamepad:true,NostrSignConsent:true,NostrIdentityPicker:true,MediaRegistrationConsent:true,RentalPurchaseConsent:true,AppLoadingScreen:true,AppSlowLoadNotice:true}}});await settle();return wrapper}
function frame(){return document.body.querySelector('iframe')!}
function listen(f=frame()){return vi.spyOn(f.contentWindow!,'postMessage')}
function send(f:HTMLIFrameElement,data:any,origin='https://video.example'){window.dispatchEvent(new MessageEvent('message',{source:f.contentWindow,origin,data}))}
function connected(spy:any){return spy.mock.calls.map((x:any)=>x[0]).filter((x:any)=>x.type==='archipelago:video-state'&&x.state==='connected').slice(-1)[0]!}
async function enter(f=frame()){
 const spy=listen(f);send(f,{type:'archipelago:video-ready',version:1});await settle();const c=connected(spy);expect(c).toBeTruthy()
 const acquisition=crypto.randomUUID(), source=f.contentWindow!, before=calls.filter(x=>x.action==='enter').length
 send(f,{type:'archipelago:video-request',version:1,session:c.session,acquisition,action:'reserve'});await settle()
 expect(spy).toHaveBeenCalledWith(expect.objectContaining({state:'reserved',acquisition}),'https://video.example')
 Object.defineProperty(document,'fullscreenElement',{configurable:true,value:f})
 send(f,{type:'archipelago:video-request',version:1,session:c.session,acquisition,action:'enter',width:640,height:480,playing:true});await settle()
 expect(calls.filter(x=>x.action==='enter')).toHaveLength(before+1)
 return {spy,c,source,acquisition,session:calls.filter(x=>x.action==='arm').slice(-1)[0]!.id}
}
// Explicit transport substitutions for the two independent retirement barriers.
// Real paired-child positive/negative coverage lives in CopySharedArbitration.
async function settleOwner(owner:Awaited<ReturnType<typeof enter>>) {
 bridge.onmessage({data:JSON.stringify({type:'event',session:owner.session,state:'restored'})});await settle()
 window.dispatchEvent(new MessageEvent('message',{source:owner.source,origin:'https://video.example',data:{type:'archipelago:video-request',version:1,session:owner.c.session,acquisition:owner.acquisition,action:'release',presentationSettled:true}}));await settle()
}
beforeEach(()=>{
 clearAppLaunchPolicy();resumeAppLaunchPolicy()
 vi.useFakeTimers({toFake:['setTimeout','clearTimeout','setInterval','clearInterval','Date']});vi.setSystemTime(new Date('2026-10-25T12:00:00Z'))
 localStorage.clear();localStorage.setItem('neode-auth','true');pinia=createPinia();setActivePinia(pinia);store=useAppStore();calls=[]
 __setSignedCatalogForTests(null)
 fetcher=vi.fn(async(url:string)=>{if(url==='/api/app-catalog')return {ok:true,json:async()=>({apps:{[id]:entry()}})};throw Error('unexpected fetch '+url)})
 vi.stubGlobal('fetch',fetcher);vi.stubGlobal('requestAnimationFrame',vi.fn(()=>1));vi.stubGlobal('WebSocket',class{constructor(){throw Error('Network forbidden')}})
 bridge={onmessage:null,postMessage:(raw:string)=>{const msg=JSON.parse(raw);calls.push(msg);queueMicrotask(()=>bridge.onmessage?.({data:JSON.stringify({id:msg.id,...(msg.action==='enter'?{active:true}:{})})}))}}
 ;(window as any).ArchipelagoCloudVideo=bridge
 Object.defineProperty(document,'fullscreenElement',{configurable:true,value:null});document.exitFullscreen=vi.fn(async()=>{Object.defineProperty(document,'fullscreenElement',{configurable:true,value:null})})
})
describe('activation blockers retained as failing acceptance probes',()=>{
 it('suspension must remove optional policy and release an admitted native session',async()=>{
  await mounted();const active=await enter();await wrapper!.setProps({suspended:true});await settle()
  expect({policy:frame().getAttribute('allow'),released:calls.some(x=>x.action==='release'&&x.session===active.session)}).toEqual({policy:"clipboard-write 'src'",released:true})
  const count=calls.length
  send(frame(),{type:'archipelago:video-ready',version:1})
  send(frame(),{type:'archipelago:video-request',version:1,session:active.c.session,action:'enter',width:640,height:480,playing:true})
  await settle();expect(calls.length).toBe(count)
  await settleOwner(active)
  await wrapper!.setProps({suspended:false});await settle()
  const resumed=await enter();expect(resumed.c.session).not.toBe(active.c.session)
 })
 it('real logout must invalidate cached grants before a later installed-state refresh',async()=>{
  await mounted();const active=await enter();await store.logout();await settle();expect(document.querySelector('iframe')).toBeNull()
  expect(calls).toContainEqual(expect.objectContaining({action:'release',session:active.session}))
  expect(appIframePermissions(id,'1')).toBe('')
 })
 it('a warm public denial must be revalidated rather than retaining cached grants',async()=>{
  await mounted();const active=await enter();fetcher.mockResolvedValue({ok:false});const ok=await ensureAppLaunchPolicy();await settle()
  expect({ok,policy:frame().getAttribute('allow'),released:calls.some(x=>x.action==='release'&&x.session===active.session)}).toEqual({ok:false,policy:"clipboard-write 'src'",released:true})
 })
 it('direct node mount must load its actual node policy without a prior launcher visit',async()=>{
  const node='node-demo-direct';fetcher.mockImplementation(async(url:string)=>({ok:true,json:async()=>url==='/api/node-app-catalog'?{scope:'single-node-demo',expires_at:new Date(Date.now()+1000).toISOString(),apps:{[node]:entry(node)}}:{apps:{}}}))
  await mounted(node);expect(fetcher.mock.calls.map((x:any)=>x[0])).toContain('/api/node-app-catalog')
  expect(frame().getAttribute('allow')).toContain("picture-in-picture 'src'")
  await enter()
 })
})
afterEach(()=>{wrapper?.unmount();wrapper=undefined;disposePinia(pinia);vi.clearAllTimers();vi.useRealTimers();vi.unstubAllGlobals();delete(window as any).ArchipelagoCloudVideo;document.body.innerHTML='';__setSignedCatalogForTests(null)})
describe('logout fetch fencing',()=>{
 for (const path of ['public','node','storefront']) for (const phase of ['response','body']) it(`does not restore ${path} policy from a pre-logout ${phase}`,async()=>{
  const node='node-demo-late';let resolve!:(value:any)=>void
  const late=new Promise(r=>{resolve=r})
  fetcher.mockImplementation((url:string)=>url===(path==='node'?'/api/node-app-catalog':'/api/app-catalog')?(phase==='body'?Promise.resolve({ok:true,json:()=>late}):late):Promise.resolve({ok:false}))
  const pending=path==='node'?ensureNodeAppAvailable(node):path==='storefront'?fetchAppCatalog():ensureAppLaunchPolicy()
  await settle()
  await store.logout()
  const value={scope:'single-node-demo',expires_at:new Date(Date.now()+1000).toISOString(),apps:path==='node'?{[node]:entry(node)}:{[id]:entry()}}
  resolve(phase==='body'?value:{ok:true,json:async()=>value})
  await pending;await settle()
  expect(appIframePermissions(path==='node'?node:id,'1')).toBe('')
 })
 for (const kind of ['public','node']) it(`keeps new ${kind} request ownership after old completion`,async()=>{
  const node='node-demo-race', key=kind==='node'?node:id
  const request=()=>kind==='node'?ensureNodeAppAvailable(node):ensureAppLaunchPolicy()
  let oldResolve!:(v:any)=>void,newResolve!:(v:any)=>void
  fetcher.mockImplementationOnce(()=>new Promise(r=>{oldResolve=r})).mockImplementationOnce(()=>new Promise(r=>{newResolve=r}))
  const old=request();await store.logout()
  const {rpcClient}=await import('@/api/rpc-client')
  vi.mocked(rpcClient.call).mockResolvedValueOnce({})
  expect(await store.checkSession({allowCookieWithoutLocalMarker:true,bootstrapDashboard:false})).toBe(true)
  const current=request()
  oldResolve({ok:true,json:async()=>({scope:'single-node-demo',expires_at:new Date(Date.now()+1000).toISOString(),apps:{[key]:entry(key)}})})
  expect(await old).toBe(false);expect(appIframePermissions(key,'1')).toBe('')
  const joined=request();expect(fetcher).toHaveBeenCalledTimes(2)
  newResolve({ok:true,json:async()=>({scope:'single-node-demo',expires_at:new Date(Date.now()+1000).toISOString(),apps:{[key]:entry(key)}})})
  expect(await current).toBe(true);expect(await joined).toBe(true);expect(appIframePermissions(key,'1')).toContain("camera 'src'")
 })
})
describe('mounted real parent resolver store PiP closure',()=>{
 it('connects after delayed initial policy resolution without an iframe load',async()=>{
  let resolve!: (value:any)=>void
  fetcher.mockImplementation(()=>new Promise(r=>{resolve=r}))
  await mounted();const spy=listen();expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'")
  resolve({ok:true,json:async()=>({apps:{[id]:entry()}})});await settle();expect(connected(spy)).toBeTruthy()
 })
 it('rejects obsolete frame messages and releases the exact native session on refresh and teardown',async()=>{
  await mounted();const previous=frame(),oldWindow=previous.contentWindow;const first=await enter(previous)
  wrapper!.findComponent({name:'AppSessionHeader'}).vm.$emit('refresh');await settle()
  expect(frame()).not.toBe(previous);expect(previous.isConnected).toBe(false)
  expect(calls).toContainEqual(expect.objectContaining({action:'release',session:first.session}))
  const before=calls.length
  window.dispatchEvent(new MessageEvent('message',{source:oldWindow,origin:'https://video.example',data:{type:'archipelago:video-request',version:1,session:first.c.session,action:'enter',width:640,height:480,playing:true}}));await settle();expect(calls.length).toBe(before)
  await settleOwner(first)
  const second=await enter();expect(second.c.session).not.toBe(first.c.session)
  wrapper!.unmount();wrapper=undefined;await settle();expect(calls).toContainEqual(expect.objectContaining({action:'release',session:second.session}));expect(document.querySelector('iframe')).toBeNull()
 })
 it('revokes optional delegation and PiP through real installed-store version change',async()=>{
  await mounted();const active=await enter();store.data!['package-data'][id]!.manifest.version='2';await settle()
  expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'");expect(calls).toContainEqual(expect.objectContaining({action:'release',session:active.session}))
 })
 it('expires a real loaded node policy and releases its admitted native session',async()=>{
  const node='node-demo-fixture';fetcher.mockImplementation(async(url:string)=>({ok:true,json:async()=>url==='/api/node-app-catalog'?{scope:'single-node-demo',expires_at:new Date(Date.now()+1000).toISOString(),apps:{[node]:entry(node)}}:{apps:{}}}))
  expect(await ensureNodeAppAvailable(node)).toBe(true);await mounted(node);const active=await enter()
  await vi.advanceTimersByTimeAsync(1001);await settle()
  expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'");expect(calls).toContainEqual(expect.objectContaining({action:'release',session:active.session}))
 })
 it('denies a cold failed policy load and wrong-origin child messages',async()=>{
  fetcher.mockResolvedValue({ok:false});await mounted();const spy=listen();send(frame(),{type:'archipelago:video-ready',version:1});await settle();expect(connected(spy)).toBeUndefined();expect(calls).toEqual([])
  __setSignedCatalogForTests({apps:{[id]:entry()}} as any);await settle();spy.mockClear();send(frame(),{type:'archipelago:video-ready',version:1},'https://foreign.example');await settle();expect(connected(spy)).toBeUndefined();expect(calls).toEqual([])
 })
 it('shares the real channel sequentially with Cloud without cross-session command routing',async()=>{
  await mounted();const app=await enter();const video=document.createElement('video');video.pause=vi.fn();video.play=vi.fn(async()=>{})
  Object.defineProperties(video,{videoWidth:{value:1280},videoHeight:{value:720},requestFullscreen:{value:vi.fn(async()=>{Object.defineProperty(document,'fullscreenElement',{configurable:true,value:video})})}})
  let cloud!:ReturnType<typeof useCompanionVideoPip>
  const cloudHost=mount(defineComponent({setup(){cloud=useCompanionVideoPip(shallowRef(video));return()=>null}}))
  try {
   const handler=bridge.onmessage;await cloud.enter();expect(bridge.onmessage).toBe(handler);expect(cloud.active.value).toBe(false)
   expect(video.requestFullscreen).not.toHaveBeenCalled();expect(calls.filter(x=>x.action==='arm')).toHaveLength(1)
   app.spy.mockClear()
   bridge.onmessage({data:JSON.stringify({type:'event',session:app.session,state:'command',command:'play'})});expect(app.spy).toHaveBeenCalledWith(expect.objectContaining({state:'command',command:'play'}),'https://video.example');expect(video.play).not.toHaveBeenCalled()
   await settleOwner(app);await cloud.enter();expect(cloud.active.value).toBe(true)
   const cloudSession=calls.filter(x=>x.action==='arm').slice(-1)[0]!.id;expect(cloudSession).not.toBe(app.session);app.spy.mockClear();vi.mocked(video.pause).mockClear()
   bridge.onmessage({data:JSON.stringify({type:'event',session:cloudSession,state:'command',command:'pause'})});expect(video.pause).toHaveBeenCalledOnce();expect(app.spy).not.toHaveBeenCalled()
   bridge.onmessage({data:JSON.stringify({type:'event',session:app.session,state:'command',command:'play'})});expect(app.spy).not.toHaveBeenCalled();expect(video.play).not.toHaveBeenCalled()
  } finally {cloudHost.unmount()}
 })
 it('loads policy on direct mount and connects the real current frame on load',async()=>{
  await mounted();expect(fetcher).toHaveBeenCalledWith('/api/app-catalog',expect.objectContaining({credentials:'include'}))
  expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'; camera 'src'; picture-in-picture 'src'; fullscreen 'src'")
  const spy=listen();frame().dispatchEvent(new Event('load'));await settle();expect(connected(spy)).toMatchObject({native:true,version:1})
 })
})

describe('independent lifecycle challenges',()=>{
 it('keeps a late initial fetch inert while suspended',async()=>{
  let resolve!:(v:any)=>void;fetcher.mockImplementation(()=>new Promise(r=>{resolve=r}))
  await mounted();await wrapper!.setProps({suspended:true});const spy=listen()
  resolve({ok:true,json:async()=>({apps:{[id]:entry()}})});await settle()
  expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'")
  send(frame(),{type:'archipelago:video-ready',version:1});await settle()
  expect(connected(spy)).toBeUndefined();expect(calls).toEqual([])
 })
 for(const value of [null,{apps:[]},{apps:'malformed'}]) it('clears warm policy on malformed response '+JSON.stringify(value),async()=>{
  await mounted();const active=await enter();fetcher.mockResolvedValue({ok:true,json:async()=>value})
  expect(await ensureAppLaunchPolicy()).toBe(false);await settle()
  expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'")
  expect(calls).toContainEqual(expect.objectContaining({action:'release',session:active.session}))
 })
 it('clears verified storefront memory and legacy storage without changing authenticated fetch options',async()=>{
  fetcher.mockImplementation(async(url:string)=>url==='/api/app-catalog'?{ok:true,json:async()=>({apps:{[id]:entry()}})}:{ok:false})
  expect(await fetchAppCatalog()).not.toBeNull();expect(localStorage.getItem('archy_catalog')).toBeNull()
  // Older builds persisted an unsigned fallback. Logout still removes it,
  // while new authenticated fetches must never recreate that authority.
  localStorage.setItem('archy_catalog',JSON.stringify({apps:{[id]:entry()}}))
  await store.logout();expect(localStorage.getItem('archy_catalog')).toBeNull()
  fetcher.mockResolvedValue({ok:false});expect(await fetchAppCatalog()).toBeNull();expect(appIframePermissions(id,'1')).toBe('')
  for(const [,opts] of fetcher.mock.calls) {expect(opts.credentials).toBe('include');expect(opts.signal).toBeDefined()}
 })
 it('does not regrant while logout RPC is still pending',async()=>{
  const {rpcClient}=await import('@/api/rpc-client')
  let finish!:(v?:any)=>void;vi.mocked(rpcClient.logout).mockImplementationOnce(()=>new Promise(r=>{finish=r}))
  await mounted();const ending=store.logout();await settle()
  expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'")
  await ensureAppLaunchPolicy();await settle()
  const observed=frame().getAttribute('allow')
  finish();await ending;await settle()
  expect(observed).toBe("clipboard-write 'src'")
 })
 it('does not restore revoked policy from an older concurrent storefront body',async()=>{
  await mounted();await enter();let finish!:(v:any)=>void
  const late=new Promise(r=>{finish=r})
  fetcher.mockImplementation(async(url:string)=>url==='/api/app-catalog'?{ok:true,json:()=>late}:{ok:false})
  const pending=fetchAppCatalog();await settle()
  fetcher.mockResolvedValue({ok:false});expect(await ensureAppLaunchPolicy()).toBe(false);await settle()
  expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'")
  finish({apps:{[id]:entry()}});await pending;await settle()
  expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'")
 })
 it('clears warm policy on a storefront authenticated denial',async()=>{
  await mounted();await enter();fetcher.mockResolvedValue({ok:false})
  await fetchAppCatalog();await settle()
  expect(frame().getAttribute('allow')).toBe("clipboard-write 'src'")
 })
})
