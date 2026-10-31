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
function entry(key=id){return {version:'1',manifest:{app:{id:key,metadata:{launch:{media_controls:'archipelago-v1',requires_host_frame:true}}}}}}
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
function retained(a:Awaited<ReturnType<typeof admit>>){expect(frame()).toBe(a.f);expect(player.playing.value).toBe(true);expect(a.out.mock.calls.filter(c=>c[0].command==='pause')).toEqual([])}


function dialog(){const node=Array.from(document.querySelectorAll('[role="dialog"]')).find(d=>d.textContent?.includes('IndeeHub · Cloud video'));expect(node).toBeDefined();return new DOMWrapper(node!)}
async function button(text:string){const b=dialog().findAll('button').find(b=>b.text().includes(text));expect(b).toBeDefined();await b!.trigger('click');await settle()}
function responses(a:Awaited<ReturnType<typeof admit>>){return a.out.mock.calls.map(c=>c[0]).filter(m=>m.type==='archipelago-media-registration-response')}
function noEffects(){expect(vi.mocked(rpcClient.call).mock.calls.filter(c=>c[0].method!=='media.registration.context')).toEqual([])}
async function approveVideo(a:Awaited<ReturnType<typeof admit>>){
 expect(dialog().text()).toContain('Choose your project video');await button('film.mp4');await button('Use this video')
 expect(dialog().text()).toContain('Approve your producer signature')
 const approved=responses(a).slice(-1)[0]!.result;expect(approved.selection).toEqual({relative_path:'Movies/film.mp4',payment_methods:['cashu']});return approved
}
function submission(data:ReturnType<typeof registration>,approved:any){return {...data,action:'submit',selection:approved.selection,approvalId:approved.approvalId,producerEvent:{...approved.event,pubkey:data.intent.producer,id:'c'.repeat(64),sig:'d'.repeat(128)}}}

describe('registration169 mounted owner controls',()=>{
 it.each(['resolve','reject'])('same-ID reopened selection remains actionable after old validation %s',async(outcome)=>{
  const a=await ready(),old=deferred(),data=registration(),bridge=setup().registrationBridge
  vi.mocked(rpcClient.call).mockImplementationOnce(()=>old.promise);send(a.source,data);await settle()
  useAppLauncherStore().closePanel();await settle();useAppLauncherStore().openSession(id);await settle()
  send(a.source,data);await settle();const replacement=bridge.request.value
  expect(dialog().text()).toContain('Choose your project video');a.out.mockClear()
  if(outcome==='resolve')old.resolve(installation());else old.reject(Error('obsolete validation'))
  await settle();expect(bridge.request.value).toBe(replacement);expect(bridge.error.value).toBe('');expect(responses(a)).toEqual([]);noEffects();retained(a)
  await approveVideo(a);expect(localStorage.getItem('archipelago:media-approval:'+requestId)).not.toBeNull();noEffects()
 })
 it.each(['resolve','reject'])('same-generation selection remains actionable after competing validation %s',async(outcome)=>{
  const a=await ready(),old=deferred(),data=registration(),bridge=setup().registrationBridge
  vi.mocked(rpcClient.call).mockImplementationOnce(()=>old.promise);send(a.source,data);await settle()
  send(a.source,data);await settle();const replacement=bridge.request.value
  if(outcome==='resolve')old.resolve(installation());else old.reject(Error('competing validation'))
  await settle();expect(bridge.request.value).toBe(replacement);expect(bridge.error.value).toBe('');expect(bridge.phase.value).toBe('select');noEffects()
  await approveVideo(a);retained(a);noEffects()
 })
 it('native Cancel retires selection and permits fresh explicit registration without effects',async()=>{
  const a=await ready(),data=registration(),bridge=setup().registrationBridge
  send(a.source,data);await settle();await button('Cancel');expect(bridge.request.value).toBeNull();expect(bridge.isBusy()).toBe(false)
  expect(responses(a).slice(-1)[0]!.error).toContain('cancelled');expect(localStorage.getItem('archipelago:media-approval:'+requestId)).toBeNull();noEffects();retained(a)
  send(a.source,data);await settle();await approveVideo(a);noEffects()
 })
 it('genuine installation mismatch and altered approval cannot dispatch preparation',async()=>{
  const a=await ready(),data=registration(),bridge=setup().registrationBridge
  vi.mocked(rpcClient.call).mockResolvedValueOnce({...installation(),appAudience:'foreign'})
  send(a.source,data);await settle();expect(bridge.request.value).toBeNull();expect(responses(a).slice(-1)[0]!.error).toContain('installed IndeeHub')
  send(a.source,data);await settle();const approved=await approveVideo(a)
  send(a.source,{...submission(data,approved),selection:{relative_path:'other.mp4',payment_methods:['cashu']}});await settle();expect(responses(a).slice(-1)[0]!.error).toContain('Approve this exact')
  send(a.source,{...submission(data,approved),producerEvent:{...approved.event,pubkey:'e'.repeat(64)}});await settle();expect(responses(a).slice(-1)[0]!.error).toContain('producer signature')
  expect(bridge.phase.value).toBe('signing');expect(bridge.error.value).toContain('producer signature');noEffects()
 })
 it('current prepare rejection retains owned approval and explicit retry succeeds',async()=>{
  const a=await ready(),data=registration(),bridge=setup().registrationBridge
  send(a.source,data);await settle();const approved=await approveVideo(a),submit=submission(data,approved)
  vi.mocked(rpcClient.call).mockRejectedValueOnce(Error('current preparation failure'))
  send(a.source,submit);await settle();expect(bridge.phase.value).toBe('signing');expect(bridge.error.value).toBe('current preparation failure');expect(dialog().text()).toContain('current preparation failure')
  expect(localStorage.getItem('archipelago:media-approval:'+requestId)).not.toBeNull()
  vi.mocked(rpcClient.call).mockResolvedValueOnce({requestId,contentId:'registered_fixture'})
  send(a.source,submit);await settle();expect(bridge.request.value).toBeNull();expect(responses(a).slice(-1)[0]!.result.contentId).toBe('registered_fixture')
  expect(vi.mocked(rpcClient.call).mock.calls.filter(c=>c[0].method==='media.registration.prepare')).toHaveLength(2)
 })
 it.each(['resolve','reject'])('old preparation %s cannot mutate reopened same-ID approval',async(outcome)=>{
  const a=await ready(),data=registration(),bridge=setup().registrationBridge,old=deferred()
  send(a.source,data);await settle();const approved=await approveVideo(a)
  vi.mocked(rpcClient.call).mockImplementationOnce(()=>old.promise);send(a.source,submission(data,approved));await settle();expect(bridge.phase.value).toBe('preparing')
  useAppLauncherStore().closePanel();await settle();useAppLauncherStore().openSession(id);await settle();send(a.source,{...data,action:'resume'});await settle()
  const replacement=bridge.request.value;expect(bridge.phase.value).toBe('signing');a.out.mockClear()
  if(outcome==='resolve')old.resolve({requestId,contentId:'registered_old'});else old.reject(Error('obsolete preparation'))
  await settle();expect(bridge.request.value).toBe(replacement);expect(bridge.phase.value).toBe('signing');expect(bridge.error.value).toBe('');expect(responses(a)).toEqual([]);retained(a)
  expect(vi.mocked(rpcClient.call).mock.calls.filter(c=>c[0].method==='media.registration.prepare')).toHaveLength(1)
 })
})
