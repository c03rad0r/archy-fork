import { verifyEvent, type Event } from 'nostr-tools'
import type { Ref, ShallowRef } from 'vue'
import { rpcClient } from '@/api/rpc-client'
import { secureUuid } from '@/utils/secureUuid'
import { installedOriginMatches, type RegistrationIntent, type RegistrationRequest } from './useMediaRegistrationBridge'

export interface MasterBinding extends Record<string, unknown> {
  version: 2|3; appAudience: string; nodeDid: string; ownerId: string; producer: string; sha256: string; sizeBytes: string
  asset: { projectId: string; contentId: string; file: string; backendScopeId: string; revision: {configuration:string;authority:string} }
  currentVerification?:{kind:string;verificationId:string;confirmationId:string;verifiedAt:number}
}
export interface MasterOperation { intent: RegistrationIntent; binding: MasterBinding; paymentMethods: string[] }
interface Saved { operation: MasterOperation; approvalId: string; event: Record<string, unknown> }
interface Pending { source: Window; origin: string; id: string; operation: MasterOperation; resolution: boolean; saved?: Saved; epoch: number }
const approvalScope='archipelago.media-master.approval.v2', recoveryScope='archipelago.media-master.resolution.v2'
function exact(a: unknown,b: unknown): boolean {
  if(a===b)return true
  if(!a||!b||typeof a!=='object'||typeof b!=='object')return false
  if(Array.isArray(a)||Array.isArray(b))return Array.isArray(a)&&Array.isArray(b)&&a.length===b.length&&a.every((v,i)=>exact(v,b[i]))
  const x=a as Record<string,unknown>,y=b as Record<string,unknown>
  return Object.keys(x).length===Object.keys(y).length&&Object.keys(x).every(k=>Object.prototype.hasOwnProperty.call(y,k)&&exact(x[k],y[k]))
}
export function masterApprovalContent(operation:MasterOperation,resolution=false) {
  return {scope:resolution?recoveryScope:approvalScope,action:resolution?'Recover or retire this original saved master preparation':'Prepare this exact saved master and rental terms',operation}
}
export function useMasterRegistrationBridge(context:{appId:()=>string;appUrl:()=>string;frameWindow:()=>Window|null},
  ui:{request:ShallowRef<RegistrationRequest|null>;phase:Ref<'select'|'resolve'|'signing'|'preparing'>;error:Ref<string>},legacyBusy:()=>boolean) {
  let pending:Pending|null=null,epoch=0,validating=false
  const key=(op:MasterOperation,resolution:boolean)=>`archipelago:master-approval:${op.intent.requestId}${resolution?':recovery':''}`
  function current(p:Pending) {return p.epoch===epoch && p.source===context.frameWindow() && context.appId()==='indeedhub' && new URL(context.appUrl(),location.origin).origin===p.origin}
  function reply(p:Pending,result?:unknown,error?:string) {if(current(p))p.source.postMessage({type:'archipelago-media-registration-response',id:p.id,...(error?{error}:{result})},p.origin)}
  function saved(op:MasterOperation,resolution:boolean):Saved|null {
    const raw=localStorage.getItem(key(op,resolution));if(raw===null)return null
    if(raw.length>32768)throw new Error('Original master approval is damaged; preserve it.')
    const value=JSON.parse(raw) as Saved
    if(!value.approvalId||!value.event||!exact(value.operation,op))throw new Error('Original master or terms changed; preserve the request.')
    return value
  }
  async function installed(origin:string,op?:MasterOperation) {
    const value=await rpcClient.call<{appId:string;appAudience:string;nodeDid:string;appOrigins:string[];masterProtocol?:string;masterProofVersions?:number[]}>({method:'media.registration.context',params:{}})
    if(value.appId!=='indeedhub'||value.masterProtocol!=='app-master-admission-v2'||!value.appOrigins.some(v=>installedOriginMatches(origin,v))||
      op&&(op.intent.appAudience!==value.appAudience||op.intent.nodeDid!==value.nodeDid||op.binding.appAudience!==value.appAudience||op.binding.nodeDid!==value.nodeDid))throw new Error('This installed node does not offer saved-master preparation.')
    if(op?.binding.version===3&&!value.masterProofVersions?.includes(3))throw new Error('Current source verification requires an updated native protocol.')
    return value
  }
  function approve() {
    const p=pending;if(!p||!current(p)||!['select','resolve'].includes(ui.phase.value))return
    try {
      const old=saved(p.operation,p.resolution)
      const value=old??{operation:p.operation,approvalId:secureUuid(),event:{kind:p.resolution?27239:27238,created_at:Math.floor(Date.now()/1000),
        tags:[['d',p.resolution?recoveryScope:approvalScope]],content:JSON.stringify(masterApprovalContent(p.operation,p.resolution))}}
      localStorage.setItem(key(p.operation,p.resolution),JSON.stringify(value));p.saved=value;ui.phase.value='signing';reply(p,value)
    }catch(error){ui.error.value=error instanceof Error?error.message:'Original approval could not be retained.'}
  }
  function cancel() {if(pending)reply(pending,undefined,'Preparation was not confirmed. Recover the same original request.');pending=null;epoch++;ui.request.value=null;ui.phase.value='select'}
  async function handle(event:MessageEvent):Promise<boolean> {
    if(typeof event.data?.action!=='string'||!event.data.action.startsWith('master-')&&event.data.action!=='metered-prepare')return false
    if(event.source!==context.frameWindow()||context.appId()!=='indeedhub'||event.origin!==new URL(context.appUrl(),location.origin).origin)return true
    const data=event.data,p={source:event.source as Window,origin:event.origin,id:data.id,epoch} as Pending
    let acquired=false
    try {
      if(typeof data.id!=='string'||!/^[0-9a-f-]{36}$/.test(data.id)||JSON.stringify(data).length>32768)return true
      if(legacyBusy()||validating)throw new Error('Finish the current native confirmation first.')
      validating=true;acquired=true
      if(data.action==='metered-prepare') {
        if(pending)throw new Error('Finish the original master preparation first.')
        const operation=structuredClone(data.operation) as {binding:MasterBinding;policy:Record<string,unknown>}
        const binding=operation?.binding,policy=operation?.policy
        const installation=await installed(p.origin)
        if(!current(p))return true
        if(!binding||![2,3].includes(binding.version)||binding.appAudience!==installation.appAudience||binding.nodeDid!==installation.nodeDid||
          (binding.version===3&&!installation.masterProofVersions?.includes(3))||!policy||Object.keys(operation).sort().join(',')!=='binding,policy')throw new Error('Metered preparation does not match this installation.')
        const signed=JSON.parse(JSON.stringify(data.producerEvent)) as Event
        const now=Math.floor(Date.now()/1000)
        if(!signed||signed.kind!==27241||signed.pubkey!==binding.producer||!verifyEvent(signed)||signed.created_at>now+30||signed.created_at+300<now||
          !exact(signed.tags,[['d','archipelago.media-stream.approval.v1']])||
          !exact(JSON.parse(signed.content),{domain:'archipelago.media-stream.approval.v1',action:'Prepare this exact film and metered rate',binding,policy}))throw new Error('Sign the exact original film and metered rate before preparing.')
        const result=await rpcClient.call({method:'media.stream.prepare',params:{binding,policy,producer_event:signed},timeout:600000})
        reply(p,result);return true
      }
      if(data.action==='master-capabilities'){
        const context=await installed(p.origin);reply(p,{protocol:'app-master-admission-v2',proofVersions:context.masterProofVersions??[2]});return true
      }
      if(data.action==='master-resolve') {
        if(pending)throw new Error('Finish the original master preparation first.')
        await installed(p.origin)
        const result=await rpcClient.call({method:'media.master.resolve',params:{ownerId:data.ownerId,producer:data.producer,asset:data.asset,...(data.fastReview===true?{fastReview:true}:{})},timeout:600000})
        reply(p,result);return true
      }
      const op=structuredClone(data.operation) as MasterOperation
      if(!op?.intent||op.intent.version!==1||![2,3].includes(op.binding?.version)||op.binding.producer!==op.intent.producer||op.binding.asset.projectId!==op.intent.projectId||!Array.isArray(op.paymentMethods)||!op.paymentMethods.length||op.paymentMethods.length>3||op.paymentMethods.some((method,i)=>!['cashu','lightning','onchain'].includes(method)||(i>0&&op.paymentMethods[i-1]!>=method)))throw new Error('Invalid exact master approval.')
      p.operation=op;p.resolution=data.action==='master-recover'||data.action==='master-recover-submit'
      await installed(p.origin,op);if(!current(p))return true
      if(data.action==='master-complete') {
        saved(op,false);saved(op,true)
        if(pending&&(!exact(pending.operation,op)||ui.phase.value==='preparing'))throw new Error('Another preparation is active.')
        localStorage.removeItem(key(op,false));localStorage.removeItem(key(op,true));pending=null;ui.request.value=null;ui.phase.value='select';reply(p,{completed:true,requestId:op.intent.requestId});return true
      }
      if(data.action==='master-approve'||data.action==='master-recover') {
        if(pending&&(!exact(pending.operation,op)||ui.phase.value==='preparing'))throw new Error('Preserve the original active preparation.')
        const old=saved(op,p.resolution)
        if(!old&&!p.resolution) {
          if(op.intent.expiresAt<=Math.floor(Date.now()/1000))throw new Error('Original approval expired. Recover or retire it.')
          const result=await rpcClient.call<{binding:MasterBinding;paymentMethods:string[]}>({method:'media.master.resolve',params:{ownerId:op.binding.ownerId,producer:op.binding.producer,asset:op.binding.asset},timeout:600000})
          if(!exact(result.binding,op.binding)||!op.paymentMethods.every(method=>result.paymentMethods.includes(method)))throw new Error('Master or receiving methods changed. Return to review.')
        }
        if(!current(p))return true
        pending=p;p.saved=old??undefined;ui.request.value={intent:op.intent,masterOperation:op,resolution:p.resolution};ui.error.value=''
        ui.phase.value=old?'signing':p.resolution?'resolve':'select'
        if(old)reply(p,old);return true
      }
      if(!['master-submit','master-recover-submit'].includes(data.action)||!pending||ui.phase.value!=='signing'||!exact(pending.operation,op)||pending.resolution!==p.resolution||!pending.saved||data.approvalId!==pending.saved.approvalId)throw new Error('Confirm the exact original master before preparing.')
      const signed=data.producerEvent,approved=pending
      if(!signed||signed.pubkey!==op.intent.producer||!exact({kind:signed.kind,created_at:signed.created_at,tags:signed.tags,content:signed.content},approved.saved!.event))throw new Error('Producer signature changed the original master approval.')
      approved.id=p.id;ui.phase.value='preparing'
      const result=await rpcClient.call({method:p.resolution?'media.master.recover':'media.master.prepare',params:{operation:op,producerEvent:signed},timeout:600000})
      if(pending!==approved)return true
      reply(approved,result);pending=null;ui.request.value=null;ui.phase.value='select'
    }catch(error){const message=error instanceof Error?error.message:'Original master result unavailable.';reply(p,undefined,message);ui.error.value=message;if(pending)ui.phase.value='signing'}
    finally{if(acquired)validating=false}
    return true
  }
  return {handle,approve,cancel,hasPending:()=>pending!==null,isBusy:()=>pending!==null||validating}
}
