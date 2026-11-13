import {mount, flushPromises, type VueWrapper} from '@vue/test-utils'
import {nextTick, ref} from 'vue'
import {createPinia, setActivePinia, disposePinia} from 'pinia'
import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest'
import AppSession from '../AppSession.vue'
import MediaLightbox from '@/components/cloud/MediaLightbox.vue'
import {attachVideoPip} from '../../../../docker/kithmoot/archipelago-video.mjs'
import {clearAppLaunchPolicy, resumeAppLaunchPolicy} from '../discover/curatedApps'
import {useAppStore} from '@/stores/app'
import {__setSignedCatalogForTests} from '../discover/curatedApps'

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
async function mounted(key=id){install(key);wrapper=mount(AppSession,{attachTo:document.body,props:{appIdProp:key},global:{plugins:[pinia],stubs:{MobileGamepad:true,NostrSignConsent:true,NostrIdentityPicker:true,MediaRegistrationConsent:true,RentalPurchaseConsent:true,AppLoadingScreen:true,AppSlowLoadNotice:true}}});await settle();return wrapper}
function frame(){return document.body.querySelector('iframe')!}
function listen(f=frame()){return vi.spyOn(f.contentWindow!,'postMessage')}
function send(f:HTMLIFrameElement,data:any,origin='https://video.example'){window.dispatchEvent(new MessageEvent('message',{source:f.contentWindow,origin,data}))}
function connected(spy:any){return spy.mock.calls.map((x:any)=>x[0]).filter((x:any)=>x.type==='archipelago:video-state'&&x.state==='connected').slice(-1)[0]!}
async function enter(f=frame()){
 const spy=listen(f);send(f,{type:'archipelago:video-ready',version:1});await settle();const c=connected(spy);expect(c).toBeTruthy()
 Object.defineProperty(document,'fullscreenElement',{configurable:true,value:f})
 send(f,{type:'archipelago:video-request',version:1,session:c.session,action:'enter',width:640,height:480,playing:true});await settle();expect(calls.map(x=>x.action)).toContain('enter');return {spy,c,session:calls.filter(x=>x.action==='arm').slice(-1)[0]!.id}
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
let lightbox:VueWrapper|undefined
let adapter:ReturnType<typeof attachVideoPip>|undefined
function child(){
 const f=frame(), frameWindow=f.contentWindow!,doc=f.contentDocument!
 const parent={postMessage:vi.fn((data:any)=>queueMicrotask(()=>window.dispatchEvent(new MessageEvent('message',{source:frameWindow,origin:'https://video.example',data})))) }
 const win=Object.assign(new EventTarget(),{parent})
 doc.open();doc.write('<html><body><button>PiP</button><span></span><video></video></body></html>');doc.close()
 const v=doc.querySelector('video')!,button=doc.querySelector('button')!,status=doc.querySelector('span')!
 Object.defineProperties(v,{videoWidth:{value:640},videoHeight:{value:480},requestFullscreen:{value:vi.fn(async()=>{
  Object.defineProperty(document,'fullscreenElement',{configurable:true,value:f})
  Object.defineProperty(doc,'fullscreenElement',{configurable:true,value:v})
 })}});v.pause=vi.fn();v.play=vi.fn(async()=>{})
 const replies=vi.spyOn(frameWindow,'postMessage').mockImplementation((data:any)=>queueMicrotask(()=>{
  const event=new MessageEvent('message',{origin:location.origin,data});Object.defineProperty(event,'source',{value:parent});win.dispatchEvent(event)
 }))
 adapter=attachVideoPip({button,status,getVideo:()=>v,dashboardOrigin:location.origin,win:win as any,doc})
 return {v,button,status,win,doc,replies,parent}
}
async function light(){
 lightbox=mount(MediaLightbox,{attachTo:document.body,props:{show:true,startIndex:0,items:[{name:'clip.mp4',path:'/clip.mp4',isDir:false}] as any,fetchBlobUrl:async()=> 'blob:clip',streamUrl:async()=> 'blob:clip'}})
 await settle();const v=document.querySelector('video')!;v.pause=vi.fn();v.play=vi.fn(async()=>{})
 Object.defineProperties(v,{videoWidth:{value:640},videoHeight:{value:480},requestFullscreen:{value:vi.fn(async()=>{Object.defineProperty(document,'fullscreenElement',{configurable:true,value:v})})}})
 return v
}
function clickPip(){(document.querySelector('[aria-label="Picture-in-picture"]') as HTMLButtonElement).click()}
async function reserve(){const f=frame(),spy=listen(f);send(f,{type:'archipelago:video-ready',version:1});await settle();const c=connected(spy);send(f,{type:'archipelago:video-request',version:1,session:c.session,acquisition:crypto.randomUUID(),action:'reserve'});await settle();return {f,spy,c}}
void enter; void reserve
afterEach(()=>{adapter?.dispose();adapter=undefined;lightbox?.unmount();lightbox=undefined;wrapper?.unmount();wrapper=undefined;disposePinia(pinia);vi.clearAllTimers();vi.useRealTimers();vi.unstubAllGlobals();vi.restoreAllMocks();delete(window as any).ArchipelagoCloudVideo;document.body.innerHTML='';__setSignedCatalogForTests(null)})
// This fixture executes real host/child code; fullscreen and native events are
// synthetic. A restored event here is NOT evidence of actual browser/OS exit.
function childAcks(c:ReturnType<typeof child>){return c.parent.postMessage.mock.calls.map(x=>x[0]).filter(x=>x.action==='release'&&x.presentationSettled===true)}
async function acquire(entered:boolean){
 await mounted();const c=child();await settle();c.button.click();await settle()
 const owner=c.replies.mock.calls.map(x=>x[0] as any).find(x=>x.state==='reserved');expect(owner).toBeTruthy()
 if(entered){c.button.click();await settle();expect(calls.filter(x=>x.action==='enter')).toHaveLength(1)}
 return {c,owner}
}
function confirmAck(c:ReturnType<typeof child>,owner:any){
 expect(childAcks(c)).toEqual([expect.objectContaining({version:1,session:owner.session,acquisition:owner.acquisition,presentationSettled:true})])
}
describe('198 retained cleanup receiver fences',()=>{
 it.each(['source','origin','session','acquisition','version','type','action','presentationSettled'])('rejects wrong %s after full unmount, then accepts real child cleanup',async(field)=>{
  const {c,owner}=await acquire(true);const oldSource=frame().contentWindow!;const v=await light();const nativeId=calls.find(x=>x.action==='arm').id
  let done!:()=>void;c.doc.exitFullscreen=vi.fn(()=>new Promise<void>(resolve=>{done=()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});resolve()}}))
  wrapper!.unmount();wrapper=undefined;await settle();await mounted()
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'restored'})});await settle()
  const data:any={type:'archipelago:video-request',version:1,action:'release',session:owner.session,acquisition:owner.acquisition,presentationSettled:true}
  if(field==='session'||field==='acquisition')data[field]=crypto.randomUUID()
  if(field==='version')data.version=2
  if(field==='type')data.type='archipelago:video-ready'
  if(field==='action')data.action='reserve'
  if(field==='presentationSettled')data.presentationSettled='true'
  window.dispatchEvent(new MessageEvent('message',{source:field==='source'?frame().contentWindow:oldSource,origin:field==='origin'?'https://wrong.example':'https://video.example',data}))
  await settle();clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled();expect(childAcks(c)).toEqual([])
  done();await settle();confirmAck(c,owner);clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
 })
 it('retains only cleanup reception while absent and removes receiver after exact settlement',async()=>{
  const added=vi.spyOn(window,'addEventListener'),removed=vi.spyOn(window,'removeEventListener')
  const {c,owner}=await acquire(true);const oldSource=frame().contentWindow!;const v=await light();const nativeId=calls.find(x=>x.action==='arm').id
  const receiver=added.mock.calls.find(([type,fn])=>type==='message'&&typeof fn==='function'&&fn.name==='handleCleanup')?.[1];expect(receiver).toBeTruthy()
  let done!:()=>void;c.doc.exitFullscreen=vi.fn(()=>new Promise<void>(resolve=>{done=()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});resolve()}}))
  wrapper!.unmount();wrapper=undefined;await settle()
  expect(removed.mock.calls.some(([type,fn])=>type==='message'&&fn===receiver)).toBe(false)
  const callCount=calls.length,replyCount=c.replies.mock.calls.length
  for(const data of [{type:'archipelago:video-ready',version:1},...['reserve','enter','state'].map(action=>({type:'archipelago:video-request',version:1,action,session:owner.session,acquisition:owner.acquisition,width:640,height:480,playing:true}))]){
   window.dispatchEvent(new MessageEvent('message',{source:oldSource,origin:'https://video.example',data}))
  }
  await settle();expect(calls).toHaveLength(callCount);expect(c.replies.mock.calls).toHaveLength(replyCount)
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'closed'})});await settle()
  done();await settle();confirmAck(c,owner)
  expect(removed.mock.calls.filter(([type,fn])=>type==='message'&&fn===receiver)).toHaveLength(1)
  clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
  bridge.onmessage({data:JSON.stringify({type:'event',session:'wrong-session',state:'restored'})});await settle()
  clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'restored'})});await settle()
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
  // Duplicate old cleanup cannot retire the newly acquired Cloud lease.
  window.dispatchEvent(new MessageEvent('message',{source:oldSource,origin:'https://video.example',data:childAcks(c)[0]}));await settle()
  expect(document.fullscreenElement).toBe(v)
 })
 it('rejected child exit stays reserved even if child readback cleared before rejection',async()=>{
  const {c}=await acquire(true);const v=await light();const nativeId=calls.find(x=>x.action==='arm').id
  c.doc.exitFullscreen=vi.fn(async()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});throw Error('exit rejected after clear')})
  wrapper!.unmount();wrapper=undefined;await settle();await mounted()
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'restored'})});await settle()
  expect(c.doc.fullscreenElement).toBeNull();expect(childAcks(c)).toEqual([])
  clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
 })
})
