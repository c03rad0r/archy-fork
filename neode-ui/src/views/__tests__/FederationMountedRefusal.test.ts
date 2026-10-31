import {afterEach,beforeEach,describe,it,expect,vi} from 'vitest'
import {mount,flushPromises} from '@vue/test-utils'
import {ref,nextTick} from 'vue'
import Federation from '../Federation.vue'
import Panel from '../federation/PendingRequestsPanel.vue'
import MapView from '@/components/federation/NetworkMap3D.vue'
import {gsap} from '@/utils/motion'
const env=vi.hoisted(()=>({view:'requests'}))
vi.mock('vue-router',()=>({useRoute:()=>({query:{view:env.view},hash:''}),useRouter:()=>({replace:vi.fn()})}))
vi.mock('@/stores/app',()=>({useAppStore:()=>({serverName:'Fixture node'})}))
vi.mock('@/stores/sync',()=>({useSyncStore:()=>({serverInfo:{version:'fixture'}})}))
vi.mock('@/stores/transport',()=>({useTransportStore:()=>({fetchPeers:vi.fn(),peers:[]})}))
// Unrelated cached peer/status resource seam; pending ordering remains real parent code.
vi.mock('@/composables/useCachedResource',()=>({useCachedResource:(o:any)=>{
 const data=ref(o.key==='federation.nodes'?[]:null);const loadState=ref('ready')
 return {data,loadState,error:ref(null),refresh:async()=>{data.value=await o.fetcher();return data.value}}
}}))
const stubs=Object.fromEntries(['FederationHeader','DidCardMobile','RotateDidModal','QuickActions','NodeList','NodeDetailModal','JoinModal','DiscoverModal','PresenceSignModal','TrustPasswordModal'].map(x=>[x,true]))
const deferred=()=>{let resolve!:(x:any)=>void;const promise=new Promise<any>(r=>resolve=r);return {promise,resolve}}
const row=(extra={})=>({id:'request-a',from_name:'Waiting A',from_nostr_npub:'npub-fixture',from_did:'did:fixture:a',from_nostr_pubkey:'key-fixture',message:'Request text',received_at:new Date().toISOString(),state:'pending',outbound:false,...extra})
const ok=(result:any)=>({ok:true,status:200,json:async()=>({result})})
const refusal=(message:string)=>({ok:true,status:200,json:async()=>({error:{code:-1,message}})})
let wrapper:any;let calls:any[];let rows:any[];let peerRows:any[];let mutation:(m:string)=>Promise<any>;let listing:()=>Promise<any>;let reduced=true
const mutations=()=>calls.filter(c=>/federation\.(approve|reject|cancel)-request/.test(c.method))
const lists=()=>calls.filter(c=>c.method==='federation.list-pending-requests')
async function settle(){await flushPromises();await nextTick()}
function finishMotion(){gsap.globalTimeline.time(gsap.globalTimeline.time()+4,false);gsap.ticker.tick()}
async function start(view='requests'){
 env.view=view;wrapper=mount(Federation,{attachTo:document.body,global:{stubs}});await settle();finishMotion();await settle();return wrapper
}
function requestGlyph(){return wrapper.findAll('svg title').find((x:any)=>x.text()==='Peer request from Waiting A')?.element.parentElement}
async function mapClick(action:string){const glyph=requestGlyph();expect(glyph).toBeTruthy();glyph.dispatchEvent(new MouseEvent('click',{bubbles:true}));await nextTick();await wrapper.get(action==='approve'?'.nm-accept':'.nm-reject').trigger('click');await settle()}
async function panelClick(action:string){const b=wrapper.findComponent(Panel).findAll('button').find((x:any)=>x.text()===({approve:'Approve',reject:'Reject',cancel:'Cancel'} as any)[action]);expect(b).toBeTruthy();await b.trigger('click');await settle()}
function pendingVisual(){const g=requestGlyph();expect(g).toBeTruthy();expect(Number(g.getAttribute('opacity'))).toBeGreaterThan(0.01);expect(Number(g.getAttribute('transform').match(/scale\(([^)]+)\)/)[1])).toBeGreaterThan(0.01);expect(g.querySelector('circle[stroke-dasharray="3 3"]')).toBeTruthy();expect(g.querySelector('circle[stroke="#facc15"]')).toBeTruthy();expect(wrapper.findComponent(MapView).props('requests')).toHaveLength(1);expect(wrapper.findComponent(MapView).props('nodes').filter((n:any)=>!n.is_self)).toHaveLength(0)}
beforeEach(()=>{
 vi.useFakeTimers();calls=[];peerRows=[];rows=[row()];mutation=async()=>ok({});listing=async()=>ok({requests:rows});localStorage.setItem('neode_did','did:fixture:self')
 vi.stubGlobal('matchMedia',()=>({matches:reduced,addEventListener(){},removeEventListener(){}}))
 vi.spyOn(HTMLElement.prototype,'clientWidth','get').mockReturnValue(800)
 vi.spyOn(HTMLElement.prototype,'clientHeight','get').mockReturnValue(600)
 vi.spyOn(HTMLElement.prototype,'getBoundingClientRect').mockReturnValue({width:800,height:600,x:0,y:0,top:0,left:0,bottom:600,right:800,toJSON(){}})
 vi.stubGlobal('ResizeObserver',class{cb:any;constructor(cb:any){this.cb=cb}observe(){this.cb()}disconnect(){}})
 vi.stubGlobal('fetch',vi.fn(async(_u:any,init:any)=>{const c=JSON.parse(init.body);calls.push(c)
 if(/federation\.(approve|reject|cancel)-request/.test(c.method))return mutation(c.method)
 if(c.method==='federation.list-pending-requests')return listing()
 return ok(c.method==='federation.list-nodes'?{nodes:peerRows}:c.method==='node.did'?{did:'did:fixture:self'}:c.method==='handshake.poll'?{skipped:['opaque-value']}:{nodes:[]})
 }))
})
afterEach(()=>{wrapper?.unmount();wrapper=null;gsap.globalTimeline.clear();gsap.ticker.sleep();vi.clearAllTimers();vi.useRealTimers();vi.restoreAllMocks();vi.unstubAllGlobals();document.body.innerHTML='';reduced=true})
describe('mounted Federation + real map/panel + real shared RPC',()=>{
 for(const view of ['requests','map'])for(const action of view==='map'?['approve','reject']:['approve','reject','cancel'])for(const motion of view==='map'?[true,false]:[true]){
 it(`${view} ${action} refusal preserves waiting DOM, escaped text and busy cleanup reduced=${motion}`,async()=>{
 reduced=motion;if(action==='cancel')rows=[row({state:'sent',outbound:true})]
 const gate=deferred();mutation=()=>gate.promise;await start(view);const initialLists=lists().length
 await (view==='map'?mapClick(action):panelClick(action));expect(mutations()).toHaveLength(1);expect(wrapper.findComponent(Panel).props('busyId')).toBe('request-a')
 if(view==='map'){finishMotion();pendingVisual()}
 const message='Not supported: network <img src=x onerror="alert(1)"> & refusal';gate.resolve(refusal(message));await settle();await vi.advanceTimersByTimeAsync(2000);await settle()
 expect(mutations()).toHaveLength(1);expect(lists()).toHaveLength(initialLists);expect(wrapper.get('[role="alert"]').text()).toBe(message);expect(wrapper.find('[role="alert"] img').exists()).toBe(false)
 expect(wrapper.findComponent(Panel).props('busyId')).toBe(null);expect(wrapper.findComponent(Panel).text()).toContain('Waiting A');expect(wrapper.findComponent(Panel).findAll('button').every((b:any)=>!b.element.disabled)).toBe(true)
 if(view==='map'){finishMotion();pendingVisual();requestGlyph().dispatchEvent(new MouseEvent('click',{bubbles:true}));await nextTick();expect(wrapper.find('[role="dialog"]').exists()).toBe(true)}
 })}
 for(const action of ['approve','reject'])for(const failRead of [false,true])for(const motion of [true,false])it(`map ${action} delayed success only follows authoritative read; failed read=${failRead} reduced=${motion}`,async()=>{
 reduced=motion;const gate=deferred(),read=deferred();mutation=()=>gate.promise;await start('map');await mapClick(action);listing=()=>read.promise;gate.resolve(ok({delivery_pending:true,notified:true}));await settle();finishMotion();pendingVisual();expect(wrapper.findComponent(Panel).props('busyId')).toBe('request-a')
 read.resolve(failRead?refusal('Read refused'):ok({requests:[row({state:action==='approve'?'approved':'rejected'})]}));await settle();finishMotion();await settle();expect(wrapper.findComponent(Panel).props('busyId')).toBe(null)
 if(failRead){pendingVisual();expect(wrapper.get('[role="alert"]').text()).toBe('Read refused')}else{expect(requestGlyph()).toBeUndefined();expect(wrapper.findComponent(MapView).props('nodes').filter((n:any)=>!n.is_self)).toHaveLength(0);if(action==='approve')expect(wrapper.findComponent(Panel).text()).toContain('Approved — connecting')}
 })
 it('success with still-pending readback is not decision or delivery acknowledgement',async()=>{
 await start('map');mutation=async()=>ok({delivery_pending:true,notified:true});await mapClick('approve');finishMotion();pendingVisual();expect(wrapper.findComponent(Panel).props('busyId')).toBe(null);expect(wrapper.findComponent(Panel).text()).toContain('Inbound')
 })
 it('only authoritative Observer node becomes an orange peer',async()=>{
 await start('map');rows=[row({state:'approved'})];peerRows=[{did:'did:fixture:a',pubkey:'key-fixture',onion:'fixture.invalid',trust_level:'observer',name:'Observer A',added_at:new Date().toISOString()}];await mapClick('approve');finishMotion();await settle();expect(requestGlyph()).toBeUndefined();const peer=wrapper.findAll('svg g[aria-label]').find((x:any)=>x.attributes('aria-label').startsWith('Observer A:'));expect(peer).toBeTruthy();expect(peer.find('[stroke="#fb923c"]').exists()).toBe(true);expect(wrapper.findComponent(MapView).props('nodes').filter((n:any)=>!n.is_self).map((n:any)=>n.trust_level)).toEqual(['observer']);expect(wrapper.findComponent(Panel).text()).toContain('Peer added')
 })
 it('older read may progress while newer remains pending; newer refusal fences older completions',async()=>{
 await start();const old=deferred(),newer=deferred();listing=()=>old.promise;await vi.advanceTimersByTimeAsync(5000);await settle();listing=()=>newer.promise;await panelClick('approve');old.resolve(ok({requests:[row({from_name:'Older progress'})]}));await settle();expect(wrapper.findComponent(Panel).text()).toContain('Older progress');newer.resolve(refusal('Newest read refused'));await settle();expect(wrapper.get('[role="alert"]').text()).toBe('Newest read refused');expect(wrapper.findComponent(Panel).props('busyId')).toBe(null)
 })
 it('late list read after unmount cannot repopulate disposed parent state',async()=>{
 await start();const pending=deferred();listing=()=>pending.promise;await vi.advanceTimersByTimeAsync(5000);await settle();const state=wrapper.vm.$.setupState;wrapper.unmount();wrapper=null;pending.resolve(ok({requests:[row({from_name:'Disposed replacement'})]}));await settle();expect(state.pendingRequests[0].from_name).toBe('Waiting A');expect(document.body.textContent).not.toContain('Disposed replacement')
 })
 it('genuine fetch failure retries, then application network refusal stops and renders',async()=>{
 let n=0;mutation=async()=>{if(++n===1)throw new TypeError('Failed to fetch');return refusal('Not supported: network refusal')};await start();await panelClick('approve');await vi.advanceTimersByTimeAsync(2000);await settle();expect(mutations()).toHaveLength(2);expect(wrapper.get('[role="alert"]').text()).toBe('Not supported: network refusal');expect(wrapper.findComponent(Panel).props('busyId')).toBe(null)
 })
 for(const recovery of [true,false])it(`genuine transport ${recovery?'recovers':'exhausts'} existing retry budget`,async()=>{
 let n=0;mutation=async()=>{if(++n<(recovery?2:4))throw new TypeError('Failed to fetch');return ok({})};await start();await panelClick('reject');await vi.advanceTimersByTimeAsync(2000);await settle();expect(mutations()).toHaveLength(recovery?2:3);expect(wrapper.findComponent(Panel).props('busyId')).toBe(null);if(recovery)expect(wrapper.find('[role="alert"]').exists()).toBe(false);else expect(wrapper.get('[role="alert"]').text()).toBe('Failed to fetch');expect(wrapper.findComponent(Panel).text()).toContain('Waiting A')
 })
 it('newer list refusal fences late older success without replacing current rows',async()=>{
 await start();const old=deferred();listing=()=>old.promise;await vi.advanceTimersByTimeAsync(5000);await settle();listing=async()=>refusal('Newer refusal');await panelClick('approve');old.resolve(ok({requests:[row({from_name:'Stale A'})]}));await settle();expect(wrapper.get('[role="alert"]').text()).toBe('Newer refusal');expect(wrapper.findComponent(Panel).text()).toContain('Waiting A');expect(wrapper.findComponent(Panel).text()).not.toContain('Stale A')
 })
 for(const oldFails of [false,true])it(`newer settled refresh survives late old ${oldFails?'refusal':'success'}`,async()=>{
 await start('map');const old=deferred();listing=()=>old.promise;await vi.advanceTimersByTimeAsync(5000);await settle();listing=async()=>ok({requests:[row({from_name:'Newer A',state:'approved'})]});await mapClick('approve');expect(wrapper.findComponent(Panel).text()).toContain('Newer A');old.resolve(oldFails?refusal('Old refusal'):ok({requests:[row()]}));await settle();finishMotion();expect(wrapper.findComponent(Panel).text()).toContain('Newer A');expect(wrapper.findComponent(Panel).text()).not.toContain('Waiting A');expect(wrapper.find('[role="alert"]').exists()).toBe(false);expect(wrapper.findComponent(MapView).props('requests')).toHaveLength(0)
 })
})
