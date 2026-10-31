import MediaLightbox from '@/components/cloud/MediaLightbox.vue'
import {attachVideoPip} from '../../../../docker/kithmoot/archipelago-video.mjs'
import {mount, flushPromises, DOMWrapper, type VueWrapper} from '@vue/test-utils'
import {nextTick,type App} from 'vue'
import {createPinia, setActivePinia, disposePinia} from 'pinia'
import {createRouter, createMemoryHistory} from 'vue-router'
import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest'
import AppSession from '../AppSession.vue'
import Dashboard from '../Dashboard.vue'
import i18n from '@/i18n'
import {displayVersion} from '@/utils/version'
import {useAppLauncherStore} from '@/stores/appLauncher'
import GlobalAudioPlayer from '@/components/GlobalAudioPlayer.vue'
import {useAppStore} from '@/stores/app'
import {useAudioPlayer} from '@/composables/useAudioPlayer'
import {rpcClient} from '@/api/rpc-client'
import {__setSignedCatalogForTests, ensureAppLaunchPolicy} from '../discover/curatedApps'

// Substitute only I/O transports. Parent, frame, mediator, audio player/UI,
// resolver, auth/sync/app/launcher stores and unrelated UI are all real.
vi.mock('@/api/rpc-client',()=>({rpcClient:{logout:vi.fn(async()=>{}),call:vi.fn(async()=>{throw Error('unexpected RPC')})}}))
vi.mock('@/api/websocket',()=>({wsClient:{disconnect:vi.fn(),onDisconnect:vi.fn(),onReconnect:vi.fn()},applyDataPatch:vi.fn()}))

vi.mock('@/api/filebrowser-client',()=>({fileBrowserClient:{login:vi.fn(async()=>true),listDirectory:vi.fn(async()=>[{name:'film.mp4',path:'/Movies/film.mp4',isDir:false,size:1024}])}}))

const id='indeedhub'
const origin='https://dashboard.example'
let wrapper:VueWrapper|undefined, controls:VueWrapper|undefined
let pinia:ReturnType<typeof createPinia>, store:ReturnType<typeof useAppStore>
let fetcher:ReturnType<typeof vi.fn>
const player=useAudioPlayer()
function entry(key=id){return {version:'1',manifest:{app:{id:key,metadata:{launch:{media_controls:'archipelago-v1',video_pip:'archipelago-video-v1',iframe_permissions:['picture-in-picture','fullscreen'],requires_host_frame:true}}}}}}
function install(key=id){store.data={'package-data':{[key]:{manifest:{version:'1',title:'Audio fixture'},state:'running',installed:{'interface-addresses':{main:{'lan-address':origin+'/'}}}}}} as any}
async function settle(){await flushPromises();await nextTick();await vi.advanceTimersByTimeAsync(1);await flushPromises();await nextTick()}
async function mounted(key=id){
 install(key)
 const router=createRouter({history:createMemoryHistory(),routes:[{path:'/:pathMatch(.*)*',component:{template:'<div />'}}]})
 await router.push('/dashboard/apps');await router.isReady()
 await ensureAppLaunchPolicy()
 useAppLauncherStore().openSession(key)
 wrapper=mount(Dashboard,{attachTo:document.body,global:{stubs:{transition:false,'transition-group':false},plugins:[pinia,router,i18n,{install(app:App){app.config.globalProperties.$ver=displayVersion}}]}})
 controls=mount(GlobalAudioPlayer,{attachTo:document.body,global:{stubs:{transition:false,'transition-group':false},plugins:[pinia,router,i18n,{install(app:App){app.config.globalProperties.$ver=displayVersion}}]}})
 await settle()
}
function frame(){const f=document.querySelector('iframe');expect(f).not.toBeNull();return f!}
function send(source:Window,data:unknown,eventOrigin=origin){window.dispatchEvent(new MessageEvent('message',{source,origin:eventOrigin,data}))}
function state(session:string,title='Song'){return {type:'archipelago:media-state',version:1,session,available:true,title,artist:'Artist',playing:true,position:4,duration:100}}
async function admit(){
 const f=frame(),source=f.contentWindow!,out=vi.spyOn(source,'postMessage')
 send(source,{type:'archipelago:media-ready',version:1});await settle()
 const hello=out.mock.calls.map(c=>c[0]).filter(m=>m.type==='archipelago:media-connect').slice(-1)[0]!
 expect(hello).toMatchObject({version:1,session:expect.any(String)})
 send(source,state(hello.session));await settle()
 expect(player.currentName.value).toBe('Song · Artist');expect(player.playing.value).toBe(true)
 return {f,source,out,session:hello.session as string}
}
beforeEach(()=>{
 vi.useFakeTimers({toFake:['setTimeout','clearTimeout','setInterval','clearInterval','Date']});vi.setSystemTime(new Date('2026-10-25T12:00:00Z'))
 localStorage.clear();localStorage.setItem('neode-auth','true');pinia=createPinia();setActivePinia(pinia);store=useAppStore()
 __setSignedCatalogForTests(null)
 fetcher=vi.fn(async(url:string)=>{if(url==='/api/app-catalog')return {ok:true,json:async()=>({apps:{[id]:entry()}})};throw Error('unexpected fetch '+url)})
 vi.stubGlobal('fetch',fetcher);vi.stubGlobal('requestAnimationFrame',vi.fn((callback:FrameRequestCallback)=>setTimeout(()=>callback(Date.now()),0)));vi.stubGlobal('WebSocket',class{constructor(){throw Error('Network forbidden')}})
})
afterEach(()=>{wrapper?.unmount();controls?.unmount();wrapper=undefined;controls=undefined;player.stop();disposePinia(pinia);vi.clearAllTimers();vi.useRealTimers();vi.unstubAllGlobals();vi.restoreAllMocks();document.body.innerHTML='';__setSignedCatalogForTests(null)})



const requestId='12345678-1234-4234-8234-123456789abc'
function setup(){return (wrapper!.findComponent(AppSession).vm as any).$.setupState}
function installation(){return {appId:id,appAudience:id,nodeDid:'did:key:fixture',appOrigins:[origin]}}
function registration(){return {type:'archipelago-media-registration-request',id:requestId,action:'select',intent:{version:1,requestId,nonce:'a'.repeat(64),producer:'b'.repeat(64),appAudience:id,nodeDid:'did:key:fixture',projectId:'project',priceSats:1,viewingSeconds:60,createdAt:Math.floor(Date.now()/1000),expiresAt:Math.floor(Date.now()/1000)+300}}}
function deferred(){let resolve!:(v:any)=>void,reject!:(e:Error)=>void;const promise=new Promise<any>((a,b)=>{resolve=a;reject=b});return {promise,resolve,reject}}
async function ready(){vi.mocked(rpcClient.call).mockReset();vi.mocked(rpcClient.call).mockResolvedValue(installation());await mounted();const a=await admit();setup().showIdentityPicker=false;await settle();vi.mocked(rpcClient.call).mockClear();return a}
function retained(a:Awaited<ReturnType<typeof admit>>){expect(frame()).toBe(a.f);expect(a.f.isConnected).toBe(true);expect(a.f.contentWindow).toBe(a.source);expect(a.out.mock.calls.filter(c=>c[0].type==='archipelago:media-connect').every(c=>c[0].session===a.session)).toBe(true);expect(player.playing.value).toBe(true);expect(a.out.mock.calls.filter(c=>c[0].command==='pause')).toEqual([])}


function dialog(){const node=Array.from(document.querySelectorAll('[role="dialog"]')).find(d=>d.textContent?.includes('IndeeHub · Cloud video'));expect(node).toBeDefined();return new DOMWrapper(node!)}
async function button(text:string){const b=dialog().findAll('button').find(b=>b.text().includes(text));expect(b).toBeDefined();await b!.trigger('click');await settle()}
function responses(a:Awaited<ReturnType<typeof admit>>){return a.out.mock.calls.map(c=>c[0]).filter(m=>m.type==='archipelago-media-registration-response')}
function noEffects(){
 const calls=vi.mocked(rpcClient.call).mock.calls
 // The remounted dashboard reads its new sign-in notice once. It is not a
 // resumed registration mutation; keep every other unexpected call forbidden.
 expect(calls.filter(c=>c[0].method==='auth.signer.status').length).toBeLessThanOrEqual(1)
 expect(calls.filter(c=>!['media.registration.context','auth.signer.status'].includes(c[0].method))).toEqual([])
}


let lightbox:VueWrapper|undefined
let adapter:ReturnType<typeof attachVideoPip>|undefined
let native:any, nativeCalls:any[]
beforeEach(()=>{
 nativeCalls=[]
 native={onmessage:null,postMessage:(raw:string)=>{const m=JSON.parse(raw);nativeCalls.push(m);queueMicrotask(()=>native.onmessage?.({data:JSON.stringify({id:m.id,...(m.action==='enter'?{active:true}:{})})}))}}
 ;(window as any).ArchipelagoCloudVideo=native
 Object.defineProperty(document,'fullscreenElement',{configurable:true,value:null})
 document.exitFullscreen=vi.fn(async()=>{Object.defineProperty(document,'fullscreenElement',{configurable:true,value:null})})
})
afterEach(()=>{adapter?.dispose();adapter=undefined;lightbox?.unmount();lightbox=undefined;delete(window as any).ArchipelagoCloudVideo})
function child(a:Awaited<ReturnType<typeof admit>>){
 const doc=a.f.contentDocument!,parent={postMessage:(data:any)=>queueMicrotask(()=>send(a.source,data))}
 const win=Object.assign(new EventTarget(),{parent})
 // Build the child DOM without document.close(): that emits a navigation load
 // and reconnects the real audio bridge after its admission in this fixture.
 const html=doc.createElement('html'),body=doc.createElement('body')
 html.appendChild(body);doc.appendChild(html)
 body.innerHTML='<button>PiP</button><span></span><video></video>'
 const v=doc.querySelector('video')!,button=doc.querySelector('button')!,status=doc.querySelector('span')!
 Object.defineProperties(v,{videoWidth:{value:640},videoHeight:{value:480},requestFullscreen:{value:vi.fn(async()=>{
  Object.defineProperty(document,'fullscreenElement',{configurable:true,value:a.f})
  Object.defineProperty(doc,'fullscreenElement',{configurable:true,value:v})
 })}});v.pause=vi.fn();v.play=vi.fn(async()=>{})
 a.out.mockImplementation((data:any)=>queueMicrotask(()=>{
  const event=new MessageEvent('message',{origin:location.origin,data});Object.defineProperty(event,'source',{value:parent});win.dispatchEvent(event)
 }))
 adapter=attachVideoPip({button,status,getVideo:()=>v,dashboardOrigin:location.origin,win:win as any,doc})
 return {v,button,status,doc}
}
async function light(){
 // Match the existing roots: VTU's global stub registry otherwise replaces
 // Dashboard's real Transition on its next render, remounting the retained frame.
 lightbox=mount(MediaLightbox,{attachTo:document.body,global:{stubs:{transition:false,'transition-group':false}},props:{show:true,startIndex:0,items:[{name:'clip.mp4',path:'/clip.mp4',isDir:false}] as any,fetchBlobUrl:async()=> 'blob:clip',streamUrl:async()=> 'blob:clip'}})
 await settle();const v=document.querySelector('video')!;v.pause=vi.fn();v.play=vi.fn(async()=>{})
 Object.defineProperties(v,{videoWidth:{value:640},videoHeight:{value:480},requestFullscreen:{value:vi.fn(async()=>{Object.defineProperty(document,'fullscreenElement',{configurable:true,value:v})})}})
 return v
}
function clickPip(){(document.querySelector('[aria-label="Picture-in-picture"]') as HTMLButtonElement).click()}
function restored(id:string){native.onmessage({data:JSON.stringify({type:'event',session:id,state:'restored'})})}

//210: same real Dashboard/audio/registration/paired-child composition, with
//full owner teardown. Fullscreen and native transport are synthetic only.
describe('210 Dashboard full unmount composition',()=>{
 it.each(['resolve','reject'])('late old registration %s cannot own remounted audio or delayed cleanup',async(outcome)=>{
  const a=await ready(),c=child(a);await settle();const v=await light()
  c.button.click();await settle();c.button.click();await settle()
  expect(c.v.requestFullscreen).toHaveBeenCalledOnce()
  const nativeId=nativeCalls.find(m=>m.action==='arm').id
  const old=deferred(),data=registration(),oldBridge=setup().registrationBridge
  vi.mocked(rpcClient.call).mockImplementationOnce(()=>old.promise)
  send(a.source,data);await settle();expect(rpcClient.call).toHaveBeenCalledTimes(1)
  let done!:()=>void
  c.doc.exitFullscreen=vi.fn(()=>new Promise<void>(resolve=>{done=()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});resolve()}}))
  useAppLauncherStore().closePanel();await settle();retained(a)
  const focus=vi.spyOn(a.f,'focus').mockImplementation(()=>{})
  a.f.dispatchEvent(new Event('pointerdown',{bubbles:true}));await settle();expect(focus).not.toHaveBeenCalled()
  expect(oldBridge.request.value).toBeNull()
  const callsBeforeHidden=vi.mocked(rpcClient.call).mock.calls.length
  send(a.source,data);await settle();expect(rpcClient.call).toHaveBeenCalledTimes(callsBeforeHidden)
  expect(oldBridge.request.value).toBeNull();retained(a)
  // Stop the actual child, retaining its unresolved fullscreen exit.
  adapter!.stop();await settle();expect(c.doc.exitFullscreen).toHaveBeenCalledOnce()
  wrapper!.unmount();wrapper=undefined;controls!.unmount();controls=undefined;await settle()
  expect(a.f.isConnected).toBe(false)
  await mounted();const b=await admit();setup().showIdentityPicker=false;await settle()
  expect(b.f).not.toBe(a.f);expect(b.source).not.toBe(a.source);expect(b.session).not.toBe(a.session)
  const bridge=setup().registrationBridge
  send(b.source,data);await settle();const replacement=bridge.request.value
  expect(replacement).not.toBeNull();expect(bridge.phase.value).toBe('select')
  b.out.mockClear();a.out.mockClear()
  if(outcome==='resolve')old.resolve(installation());else old.reject(Error('obsolete validation after unmount'))
  await settle()
  expect(bridge.request.value).toBe(replacement);expect(bridge.phase.value).toBe('select');expect(bridge.error.value).toBe('')
  expect(responses(a)).toEqual([]);expect(responses(b)).toEqual([]);noEffects();retained(b)
  // Disposed old sender cannot acquire interactive or audio authority.
  const beforeStale=vi.mocked(rpcClient.call).mock.calls.length
  send(a.source,data);send(a.source,state(a.session,'Obsolete'));await settle()
  expect(rpcClient.call).toHaveBeenCalledTimes(beforeStale);expect(player.currentName.value).toBe('Song · Artist')
  native.onmessage({data:JSON.stringify({type:'event',session:nativeId,state:'closed'})});await settle()
  clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
  restored(nativeId);await settle();clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
  await button('Cancel');expect(bridge.request.value).toBeNull();retained(b)
  done();await settle();clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
  expect(nativeCalls.filter(m=>m.action==='arm')).toHaveLength(2)
  retained(b);noEffects()
 })
})
