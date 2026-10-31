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
function noEffects(){expect(vi.mocked(rpcClient.call).mock.calls.filter(c=>c[0].method!=='media.registration.context')).toEqual([])}
async function approveVideo(a:Awaited<ReturnType<typeof admit>>){
 expect(dialog().text()).toContain('Choose your project video');await button('film.mp4');await button('Use this video')
 expect(dialog().text()).toContain('Approve your producer signature')
 const approved=responses(a).slice(-1)[0]!.result;expect(approved.selection).toEqual({relative_path:'Movies/film.mp4',payment_methods:['cashu']});return approved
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

describe('177 full Dashboard registration with audio and paired arbitration',()=>{
 it.each(['resolve','reject'])('replacement after old validation %s preserves audio and delayed child retirement',async(outcome)=>{
  const a=await ready(),c=child(a);await settle();const v=await light()
  c.button.click();await settle();c.button.click();await settle()
  expect(c.v.requestFullscreen).toHaveBeenCalledOnce()
  const nativeId=nativeCalls.find(m=>m.action==='arm').id
  const old=deferred(),data=registration(),bridge=setup().registrationBridge
  vi.mocked(rpcClient.call).mockImplementationOnce(()=>old.promise);send(a.source,data);await settle()
  useAppLauncherStore().closePanel();await settle();retained(a)
  let done!:()=>void
  c.doc.exitFullscreen=vi.fn(()=>new Promise<void>(resolve=>{done=()=>{Object.defineProperty(c.doc,'fullscreenElement',{configurable:true,value:null});resolve()}}))
  adapter!.stop();await settle();restored(nativeId);await settle()
  clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
  useAppLauncherStore().openSession(id);await settle();send(a.source,data);await settle()
  const replacement=bridge.request.value;a.out.mockClear()
  if(outcome==='resolve')old.resolve(installation());else old.reject(Error('obsolete validation'))
  await settle()
  try {
   expect(bridge.request.value).toBe(replacement);expect(bridge.phase.value).toBe('select');expect(bridge.error.value).toBe('')
   expect(responses(a)).toEqual([]);noEffects();retained(a)
   await approveVideo(a);noEffects()
   // Signing has the header cancel control, not the select-only Cancel footer.
   await dialog().get('[aria-label="Close video registration"]').trigger('click');await settle();expect(bridge.request.value).toBeNull();retained(a)
   clickPip();await settle();expect(v.requestFullscreen).not.toHaveBeenCalled()
  } finally {done();await settle()}
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
  expect(nativeCalls.filter(m=>m.action==='arm')).toHaveLength(2)
  retained(a);noEffects()
 })
 it('explicit registration Cancel and fresh selection cannot release the competing Cloud owner',async()=>{
  const a=await ready(),c=child(a);await settle();const v=await light()
  clickPip();await settle();expect(v.requestFullscreen).toHaveBeenCalledOnce()
  c.button.click();await settle();expect(c.status.textContent).toContain('already');expect(c.v.requestFullscreen).not.toHaveBeenCalled()
  const data=registration(),bridge=setup().registrationBridge
  send(a.source,data);await settle();await button('Cancel')
  expect(bridge.request.value).toBeNull();expect(bridge.isBusy()).toBe(false)
  expect(responses(a).slice(-1)[0]!.error).toContain('cancelled');expect(localStorage.getItem('archipelago:media-approval:'+requestId)).toBeNull()
  send(a.source,data);await settle();await approveVideo(a);noEffects();retained(a)
  expect(document.fullscreenElement).toBe(v);expect(document.exitFullscreen).not.toHaveBeenCalled()
  c.button.click();await settle();expect(c.v.requestFullscreen).not.toHaveBeenCalled();expect(nativeCalls.filter(m=>m.action==='arm')).toHaveLength(1)
 })
})
