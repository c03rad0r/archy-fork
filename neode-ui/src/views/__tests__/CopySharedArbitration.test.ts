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
void enter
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
 const parent={postMessage:(data:any)=>queueMicrotask(()=>window.dispatchEvent(new MessageEvent('message',{source:frameWindow,origin:'https://video.example',data}))) }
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
 return {v,button,status,win,doc,replies}
}
async function light(){
 lightbox=mount(MediaLightbox,{attachTo:document.body,props:{show:true,startIndex:0,items:[{name:'clip.mp4',path:'/clip.mp4',isDir:false}] as any,fetchBlobUrl:async()=> 'blob:clip',streamUrl:async()=> 'blob:clip'}})
 await settle();const v=document.querySelector('video')!;v.pause=vi.fn();v.play=vi.fn(async()=>{})
 Object.defineProperties(v,{videoWidth:{value:640},videoHeight:{value:480},requestFullscreen:{value:vi.fn(async()=>{Object.defineProperty(document,'fullscreenElement',{configurable:true,value:v})})}})
 return v
}
function clickPip(){(document.querySelector('[aria-label="Picture-in-picture"]') as HTMLButtonElement).click()}
async function reserve(){const f=frame(),spy=listen(f);send(f,{type:'archipelago:video-ready',version:1});await settle();const c=connected(spy);send(f,{type:'archipelago:video-request',version:1,session:c.session,acquisition:crypto.randomUUID(),action:'reserve'});await settle();return {f,spy,c}}
afterEach(()=>{adapter?.dispose();adapter=undefined;lightbox?.unmount();lightbox=undefined;wrapper?.unmount();wrapper=undefined;disposePinia(pinia);vi.clearAllTimers();vi.useRealTimers();vi.unstubAllGlobals();vi.restoreAllMocks();delete(window as any).ArchipelagoCloudVideo;document.body.innerHTML='';__setSignedCatalogForTests(null)})
describe('mounted shared acquisition',()=>{
 it('173 hidden pre-reserved owner cannot enter or publish state',async()=>{
  await mounted();const {f,spy,c}=await reserve()
  const owner=spy.mock.calls.map(x=>x[0] as any).find(x=>x.state==='reserved')
  expect(owner).toBeTruthy()
  await wrapper!.setProps({visible:false});await settle()
  Object.defineProperty(document,'fullscreenElement',{configurable:true,value:f})
  send(f,{type:'archipelago:video-request',version:1,session:c.session,acquisition:owner.acquisition,action:'enter',width:640,height:480,playing:true})
  send(f,{type:'archipelago:video-request',version:1,session:c.session,acquisition:owner.acquisition,action:'state',playing:false})
  await settle();expect(calls).toEqual([])
  send(f,{type:'archipelago:video-request',version:1,session:c.session,acquisition:owner.acquisition,action:'release',presentationSettled:true})
  await settle();await wrapper!.setProps({visible:true});await settle()
  const v=await light();clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
 })
 it('172 hidden frame cannot reserve or enter video, but visible reopen can',async()=>{
  await mounted();const c=child();await settle()
  await wrapper!.setProps({visible:false});await settle()
  c.button.click();await settle();c.button.click();await settle()
  expect(c.replies.mock.calls.map(x=>x[0] as any).filter(x=>x.state==='reserved')).toHaveLength(0)
  expect(c.v.requestFullscreen).not.toHaveBeenCalled();expect(calls).toEqual([])
  adapter!.stop();await settle();await wrapper!.setProps({visible:true});await settle()
  c.button.click();await settle();c.button.click();await settle()
  expect(c.v.requestFullscreen).toHaveBeenCalledOnce();expect(calls.some(x=>x.action==='enter')).toBe(true)
 })
 for (const retire of ['hidden','suspended','denied']) it(`172 ${retire} permits only captured cleanup and retains both barriers`,async()=>{
  await mounted();const c=child();await settle();const v=await light()
  c.button.click();await settle();c.button.click();await settle()
  const nativeId=calls.find(x=>x.action==='arm').id
  const sender={contentWindow:frame().contentWindow} as HTMLIFrameElement
  const owner=c.replies.mock.calls.map(x=>x[0] as any).find(x=>x.state==='reserved')
  let done!:()=>void;c.doc.exitFullscreen=vi.fn(()=>new Promise<void>(resolve=>{done=()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});resolve()}}))
  await wrapper!.setProps({visible:false});await settle()
  if(retire==='suspended') await wrapper!.setProps({suspended:true})
  else if(retire==='denied') {store.data={'package-data':{}} as any;await settle()}
  else adapter!.stop()
  await settle()
  const ack={type:'archipelago:video-request',version:1,session:owner.session,acquisition:owner.acquisition,action:'release',presentationSettled:true}
  send(sender,ack,'https://wrong.example');send(sender,{...ack,session:crypto.randomUUID()});send(sender,{...ack,acquisition:crypto.randomUUID()});send(sender,{...ack,presentationSettled:false})
  window.dispatchEvent(new MessageEvent('message',{source:window,origin:'https://video.example',data:ack}))
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'restored'})});await settle()
  try {clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()}
  finally {done();await settle()}
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
 })
 it('168 suspension retirement keeps its owner-bound child barrier after admission disposal',async()=>{
  await mounted();const c=child();await settle();const v=await light()
  c.button.click();await settle();c.button.click();await settle();const nativeId=calls.find(x=>x.action==='arm').id
  let done!:()=>void;c.doc.exitFullscreen=vi.fn(()=>new Promise<void>(resolve=>{done=()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});resolve()}}))
  await wrapper!.setProps({suspended:true});await settle()
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'restored'})});await settle()
  try {clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()}
  finally {done();await settle()}
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
 })
 for (const outcome of ['unchanged','rejected-cleared','missing']) it(`168 child ${outcome} cleanup stays blocked after restored`,async()=>{
  await mounted();const c=child();await settle();const v=await light()
  c.button.click();await settle();c.button.click();await settle()
  c.doc.exitFullscreen= outcome === 'missing' ? undefined as any : vi.fn(async()=>{
   if(outcome === 'rejected-cleared') {Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});throw Error('refused')}
  })
  bridge.onmessage({data:JSON.stringify({type:'event',session:calls.find(x=>x.action==='arm').id,state:'restored'})});await settle()
  clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
 })
 it('168 successful child exit after closed cannot substitute for native restored',async()=>{
  await mounted();const c=child();await settle();const v=await light()
  c.button.click();await settle();c.button.click();await settle();const nativeId=calls.find(x=>x.action==='arm').id
  c.doc.exitFullscreen=vi.fn(async()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null})})
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'closed'})});await settle()
  clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'restored'})});await settle()
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
 })
 it('168 retiring cleanup rejects wrong origin, source, session and acquisition',async()=>{
  await mounted();const c=child();await settle();const v=await light()
  c.button.click();await settle();c.button.click();await settle()
  const sender={contentWindow:frame().contentWindow} as HTMLIFrameElement
  const owner=c.replies.mock.calls.map(x=>x[0] as any).find(x=>x.state==='reserved')
  let done!:()=>void;c.doc.exitFullscreen=vi.fn(()=>new Promise<void>(resolve=>{done=()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});resolve()}}))
  bridge.onmessage({data:JSON.stringify({type:'event',session:calls.find(x=>x.action==='arm').id,state:'restored'})});await settle()
  const ack={type:'archipelago:video-request',version:1,session:owner.session,acquisition:owner.acquisition,action:'release',presentationSettled:true}
  try {
   send(sender,ack,'https://wrong.example');send(sender,{...ack,session:crypto.randomUUID()});send(sender,{...ack,acquisition:crypto.randomUUID()})
   window.dispatchEvent(new MessageEvent('message',{source:window,origin:'https://video.example',data:ack}))
   await settle();clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
  } finally {done();await settle()}
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
 })
 it('reserves native fallback when browser advertises PiP but the video method is missing',async()=>{
  await mounted();const c=child();await settle();Object.defineProperty(c.doc,'pictureInPictureEnabled',{configurable:true,value:true})
  c.button.click();await settle();expect(c.v.requestFullscreen).not.toHaveBeenCalled();expect(c.status.textContent).toContain('again');expect(calls).toEqual([])
 })
 it('resolved fullscreen exit that retains the old element does not prove retirement',async()=>{
  await mounted();const c=child();await settle();await light();clickPip();await settle();const id=calls.find(x=>x.action==='arm').id
  document.exitFullscreen=vi.fn(async()=>{})
  ;(document.querySelector('[aria-label="Close viewer"]') as HTMLButtonElement).click();await settle()
  bridge.onmessage({data:JSON.stringify({type:'event',session:id,state:'restored'})});await settle();c.button.click();await settle()
  expect(c.status.textContent).toContain('already');expect(c.v.requestFullscreen).not.toHaveBeenCalled()
 })
 it('same-owner repeated request and stale native events cannot disturb the later Cloud owner',async()=>{
  await mounted();const c=child();await settle();const v=await light();c.button.click();await settle()
  const reserved=c.replies.mock.calls.map(x=>x[0] as any).find(x=>x.state==='reserved')
  send(frame(),{type:'archipelago:video-request',version:1,session:reserved.session,acquisition:reserved.acquisition,action:'reserve'});await settle()
  expect(c.v.requestFullscreen).not.toHaveBeenCalled();expect(calls).toEqual([])
  c.button.click();await settle();const old=calls.find(x=>x.action==='arm').id
  c.doc.exitFullscreen=vi.fn(async()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null})})
  bridge.onmessage({data:JSON.stringify({type:'event',session:old,state:'restored'})});await settle()
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce();const count=calls.length
  send(frame(),{type:'archipelago:video-request',version:1,session:reserved.session,acquisition:reserved.acquisition,action:'release',presentationSettled:true})
  bridge.onmessage({data:JSON.stringify({type:'event',session:old,state:'closed'})})
  bridge.onmessage({data:JSON.stringify({type:'event',session:old,state:'command',command:'pause'})})
  await settle();expect(calls).toHaveLength(count);expect(document.fullscreenElement).toBe(v);expect(v.pause).not.toHaveBeenCalled()
 })
 it('teardown without a child presentation settlement stays blocked',async()=>{
  await mounted();await reserve();const v=await light();wrapper!.unmount();wrapper=undefined;await settle();clickPip();await settle()
  expect(v.requestFullscreen).not.toHaveBeenCalled();expect(calls).toEqual([])
 })
 it('restored during pending fullscreen exit neither duplicates cleanup nor reassigns early',async()=>{
  await mounted();const c=child();await settle();await light();clickPip();await settle();const id=calls.find(x=>x.action==='arm').id
  let finish!:()=>void
  document.exitFullscreen=vi.fn(()=>new Promise<void>(resolve=>{finish=()=>{Object.defineProperty(document,'fullscreenElement',{configurable:true,value:null});resolve()}}))
  ;(document.querySelector('[aria-label="Close viewer"]') as HTMLButtonElement).click();await settle()
  bridge.onmessage({data:JSON.stringify({type:'event',session:id,state:'restored'})});await settle()
  expect(document.exitFullscreen).toHaveBeenCalledOnce()
  c.button.click();await settle();expect(c.status.textContent).toContain('already')
  finish();await settle();c.button.click();await settle();expect(c.status.textContent).toContain('again')
 })
 for(const first of ['app','cloud']) it(`preserves ${first}-first pending arm and winner command routing`,async()=>{
  await mounted();const c=child();await settle();const v=await light()
  let arm:any
  bridge.postMessage=(raw:string)=>{const m=JSON.parse(raw);calls.push(m);if(m.action==='arm'){arm=m;return}queueMicrotask(()=>bridge.onmessage({data:JSON.stringify({id:m.id,active:true})}))}
  if(first==='app'){c.button.click();await settle();c.button.click();await settle();clickPip()}
  else {clickPip();await settle();c.button.click()}
  await settle();expect(calls.filter(x=>x.action==='arm')).toHaveLength(1)
  expect(first==='app'?v.requestFullscreen:c.v.requestFullscreen).not.toHaveBeenCalled()
  bridge.onmessage({data:JSON.stringify({id:arm.id})});await settle()
  bridge.onmessage({data:JSON.stringify({type:'event',session:arm.id,state:'command',command:'pause'})});await settle()
  expect(first==='app'?c.v.pause:v.pause).toHaveBeenCalledOnce()
  expect(first==='app'?v.pause:c.v.pause).not.toHaveBeenCalled()
 })
 for(const action of ['close','Escape','mode']) it(`AppSession ${action} does not exit another owner fullscreen`,async()=>{
  await mounted();const v=await light();clickPip();await settle()
  if(action==='close') wrapper!.findComponent({name:'AppSessionHeader'}).vm.$emit('close')
  else if(action==='Escape') window.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape'}))
  else {
   ;(document.querySelector('[aria-label="Open fullscreen"]') as HTMLButtonElement).click();await settle()
   expect(document.querySelector('[aria-label="Open fullscreen"]')!.classList.contains('app-session-btn-active')).toBe(true)
   ;(document.querySelector('[aria-label="Right panel"]') as HTMLButtonElement).click()
  }
  await settle();expect(document.fullscreenElement).toBe(v);expect(document.exitFullscreen).not.toHaveBeenCalled()
 })
 it('Cloud losing close cannot exit the app winner fullscreen',async()=>{
  await mounted();const c=child();await settle();await light();c.button.click();await settle();c.button.click();await settle();clickPip();await settle()
  ;(document.querySelector('[aria-label="Close viewer"]') as HTMLButtonElement).click();await settle()
  expect(document.fullscreenElement).toBe(frame());expect(document.exitFullscreen).not.toHaveBeenCalled()
 })
 it('times out release without allowing acquisition or automatic retry',async()=>{
  await mounted();const c=child();await settle();const v=await light();vi.mocked(v.requestFullscreen).mockRejectedValue(Error('fullscreen refused'))
  bridge.postMessage=(raw:string)=>{const m=JSON.parse(raw);calls.push(m);if(m.action!=='release')queueMicrotask(()=>bridge.onmessage({data:JSON.stringify({id:m.id})}))}
  clickPip();await settle();await vi.advanceTimersByTimeAsync(5001);await settle();c.button.click();await settle()
  expect(c.status.textContent).toContain('already');expect(calls.filter(x=>x.action==='release')).toHaveLength(1)
 })
 it('holds app ownership while a cancelled child fullscreen is still pending',async()=>{
  await mounted();const c=child();await settle();const v=await light();c.button.click();await settle()
  let finish!:()=>void
  vi.mocked(c.v.requestFullscreen).mockImplementation(()=>new Promise<void>(resolve=>{finish=()=>{Object.defineProperty(document,'fullscreenElement',{configurable:true,value:frame()});Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:c.v});resolve()}}))
  c.doc.exitFullscreen=vi.fn(async()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});Object.defineProperty(document,'fullscreenElement',{configurable:true,value:null})})
  c.button.click();await settle();adapter!.stop();await settle();clickPip();await settle()
  expect(v.requestFullscreen).not.toHaveBeenCalled()
  finish();await settle();expect(c.doc.exitFullscreen).toHaveBeenCalledOnce()
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
 })
 it('stale same-admission child release cannot retire a newer reservation',async()=>{
  await mounted();const c=child();await settle();const v=await light();c.button.click();await settle()
  const old=c.replies.mock.calls.map(x=>x[0] as any).find(x=>x.state==='reserved')
  adapter!.stop();await settle();c.button.click();await settle()
  send(frame(),{type:'archipelago:video-request',version:1,session:old.session,acquisition:old.acquisition,action:'release',presentationSettled:true});await settle()
  clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
 })
 it('holds the reservation across cancelled late Cloud fullscreen and cleans it before reassignment',async()=>{
  await mounted();const c=child();await settle();const v=await light();let finish!:()=>void
  vi.mocked(v.requestFullscreen).mockImplementation(()=>new Promise<void>(resolve=>{finish=()=>{Object.defineProperty(document,'fullscreenElement',{configurable:true,value:v});resolve()}}))
  clickPip();await settle();(document.querySelector('[aria-label="Close viewer"]') as HTMLButtonElement).click();await settle()
  c.button.click();await settle();expect(c.status.textContent).toContain('already')
  finish();await settle();expect(document.exitFullscreen).toHaveBeenCalledOnce()
  c.button.click();await settle();expect(c.status.textContent).toContain('again')
  expect(calls.filter(x=>x.action==='enter')).toHaveLength(0)
 })
 it('keeps a rejected release blocked before native entry',async()=>{
  await mounted();const c=child();await settle();const v=await light()
  vi.mocked(v.requestFullscreen).mockRejectedValue(Error('fullscreen refused'))
  bridge.postMessage=(raw:string)=>{const m=JSON.parse(raw);calls.push(m);queueMicrotask(()=>bridge.onmessage({data:JSON.stringify({id:m.id,...(m.action==='release'?{error:'release refused'}:{})})}))}
  clickPip();await settle();c.button.click();await settle();expect(c.status.textContent).toContain('already')
 })
 it('keeps native retirement blocked after release acknowledgement and closed until restored',async()=>{
  await mounted();const c=child();await settle();await light();clickPip();await settle()
  const id=calls.find(x=>x.action==='arm').id
  ;(document.querySelector('[aria-label="Close viewer"]') as HTMLButtonElement).click();await settle()
  expect(calls.some(x=>x.action==='release'&&x.session===id)).toBe(true)
  bridge.onmessage({data:JSON.stringify({type:'event',session:id,state:'closed'})})
  c.button.click();await settle();expect(c.status.textContent).toContain('already');expect(c.v.requestFullscreen).not.toHaveBeenCalled()
  bridge.onmessage({data:JSON.stringify({type:'event',session:id,state:'restored'})});await settle()
  c.button.click();await settle();expect(c.status.textContent).toContain('again')
 })
 it('rejects legacy unreserved app enter instead of arming behind the current winner',async()=>{
  await mounted();await light();clickPip();await settle();const spy=listen();send(frame(),{type:'archipelago:video-ready',version:1});await settle()
  Object.defineProperty(document,'fullscreenElement',{configurable:true,value:frame()})
  send(frame(),{type:'archipelago:video-request',version:1,session:connected(spy).session,action:'enter',width:640,height:480,playing:true});await settle()
  expect(calls.filter(x=>x.action==='arm')).toHaveLength(1)
 })
 it('stale AppSession teardown cannot exit the Lightbox owner fullscreen',async()=>{
  await mounted();const v=await light();clickPip();await settle();expect(document.fullscreenElement).toBe(v)
  wrapper!.unmount();wrapper=undefined;await settle();expect(document.exitFullscreen).not.toHaveBeenCalled()
 })
 it('paired real child reserves first then fullscreens only on a second user click',async()=>{
  await mounted();const c=child();await settle();expect(c.replies).toHaveBeenCalledWith(expect.objectContaining({state:'connected'}),'https://video.example');c.button.click();await settle()
  expect(c.v.requestFullscreen).not.toHaveBeenCalled();expect(calls).toEqual([])
  expect(c.status.textContent).toContain('again')
  c.button.click();await settle();expect(c.v.requestFullscreen).toHaveBeenCalledOnce()
  expect(calls.map(x=>x.action)).toEqual(['arm','enter'])
 })
 it('app reservation wins before any fullscreen or native side effects',async()=>{
  await mounted();const v=await light();const app=await reserve();clickPip();await settle()
  expect(v.requestFullscreen).not.toHaveBeenCalled();expect(calls).toEqual([])
  expect(app.spy).toHaveBeenCalledWith(expect.objectContaining({state:'reserved'}),'https://video.example')
  expect(document.querySelector('[role="alert"]')?.textContent).toContain('already')
 })

 it('review: child retirement must settle before Cloud reassignment after restored',async()=>{
  await mounted();const c=child();await settle();const v=await light()
  c.button.click();await settle();c.button.click();await settle()
  const nativeId=calls.find(x=>x.action==='arm').id
  let finishChild!:()=>void
  c.doc.exitFullscreen=vi.fn(()=>new Promise<void>(resolve=>{finishChild=()=>{
   Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});resolve()
  }}))
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'restored'})})
  await settle();expect(c.doc.exitFullscreen).toHaveBeenCalledOnce()
  expect(document.exitFullscreen).toHaveBeenCalledOnce()
  clickPip();await settle()
  try {expect(v.requestFullscreen).not.toHaveBeenCalled()}
  finally {finishChild();await settle()}
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
 })

 it('review163: rejected child exit retains shared reservation after restored',async()=>{
  await mounted();const c=child();await settle();const v=await light()
  c.button.click();await settle();c.button.click();await settle()
  const nativeId=calls.find(x=>x.action==='arm').id
  c.doc.exitFullscreen=vi.fn(async()=>{throw Error('child fullscreen exit refused')})
  bridge.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'restored'})})
  await settle();expect(c.doc.exitFullscreen).toHaveBeenCalledOnce()
  expect(c.doc.fullscreenElement).toBe(c.v)
  expect(document.exitFullscreen).toHaveBeenCalledOnce()
  clickPip();await settle()
  expect(v.requestFullscreen).not.toHaveBeenCalled()
 })
})
