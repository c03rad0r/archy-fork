import { describe, it, expect, vi, afterEach } from 'vitest'
import { mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { defineComponent, nextTick } from 'vue'
import { createRouter, createMemoryHistory } from 'vue-router'
import { useCloudStore } from '@/stores/cloud'
import { useUploadNotifications } from '../useUploadNotifications'
import UploadProgress from '@/components/cloud/UploadProgress.vue'
import { fileBrowserClient } from '@/api/filebrowser-client'
const action = vi.hoisted(() => vi.fn())
vi.mock('../useToast', () => ({ useToast: () => ({ action }) }))
const origin = '/dashboard/cloud/documents?path=/uploads'
const deferred = <T,>() => { let resolve!: (v: T) => void; let reject!: (e: unknown) => void; const promise = new Promise<T>((a,b) => { resolve=a; reject=b }); return { promise, resolve, reject } }
afterEach(() => { vi.restoreAllMocks(); action.mockClear() })
async function setup(count = 1, stopAtChunk = false) {
 const pinia=createPinia();setActivePinia(pinia)
 const router=createRouter({history:createMemoryHistory(),routes:[{path:'/:pathMatch(.*)*',component:{template:'<div />'}}]})
 await router.push(origin);await router.isReady()
 const wrapper=mount(defineComponent({components:{UploadProgress},setup(){useUploadNotifications()},template:'<UploadProgress />'}),{global:{plugins:[pinia,router]}})
 const store=useCloudStore();store.currentPath='/uploads'
 vi.spyOn(fileBrowserClient,'listDirectory').mockResolvedValue([])
 vi.spyOn(fileBrowserClient as any,'ensureAuth').mockResolvedValue(undefined)
 const reached=deferred<void>();const ack=deferred<Response>()
 const requests:{url:string;method:string;aborted:boolean}[]=[]
 const stages=new Map<string,number>();const destinations=new Set<string>();let first=true
 const transport=async (url:string, init:RequestInit={}) => {
  const u=new URL(url),method=init.method||'GET';requests.push({url,method,aborted:!!init.signal?.aborted})
  const path=decodeURIComponent(u.pathname.replace(/^.*\/api\/(tus|resources)/,''))
  if(method==='DELETE'){stages.delete(path);return new Response(null,{status:404})}
  if(method==='HEAD')return stages.has(path)?new Response(null,{headers:{'Upload-Offset':String(stages.get(path)),'Upload-Length':'1'}}):new Response(null,{status:404})
  if(method==='POST'){stages.set(path,0);return new Response(null,{status:201})}
  if(method==='PATCH' && u.pathname.includes('/api/tus')){stages.set(path,1);if(stopAtChunk){reached.resolve();return ack.promise}return new Response(null,{status:204,headers:{'Upload-Offset':'1'}})}
  if(method==='PATCH'){
   const destination=decodeURIComponent(u.searchParams.get('destination')!);destinations.add(destination);stages.delete(path)
   if(first){first=false;reached.resolve();return ack.promise}
   return new Response(null,{status:200})
  }
  if(!stages.has(path))return new Response(null,{status:404})
  return new Response(JSON.stringify({size:stages.get(path),isDir:false,checksums:{sha256:'a'.repeat(64)}}),{headers:{'content-type':'application/json'}})
 }
 // Real client upload adapter; only authentication, transport and listing are synthetic.
 vi.spyOn(fileBrowserClient as any,'authedFetch').mockImplementation(transport as any)
 const run=store.uploadFiles(Array.from({length:count},(_,i)=>new File(['x'],i?'remaining.txt':'committed.txt')),origin)
 await reached.promise;await nextTick()
 expect(wrapper.text()).toContain(count===1&&!stopAtChunk?'Saving':'Uploading')
 expect(wrapper.get('[role="status"]').classes()).toContain('h-11')
 await router.push('/dashboard/apps');store.currentPath='/elsewhere'
 expect(wrapper.find('[role="status"]').exists()).toBe(false)
 return {store,router,wrapper,ack,requests,stages,destinations,run}
}
describe('independent cancellation boundary',()=>{
 it.each(['success','http-error','rejection','html'] as const)('late %s preserves committed destination and cleans only staging',async outcome=>{
  const f=await setup()
  try {
   f.store.cancelUpload()
   if(outcome==='rejection') f.ack.reject(new TypeError('reply lost'));else f.ack.resolve(new Response(null,{status:outcome==='success'||outcome==='html'?200:500,headers:outcome==='html'?{'content-type':'text/html'}:{}}))
   await f.run
   expect(f.store.upload).toMatchObject({cancelled:true,active:false,completed:outcome==='success'?1:0,saveUncertain:outcome!=='success'})
   expect(f.destinations.has('/uploads/committed.txt')).toBe(true)
   const deletes=f.requests.filter(r=>r.method==='DELETE');expect(deletes).toHaveLength(2)
   expect(deletes.every(r=>new URL(r.url).pathname.includes('/.archy-upload-')&&!r.aborted)).toBe(true)
   expect(f.stages.size).toBe(0)
   expect(action).toHaveBeenCalledTimes(1)
   const message=outcome==='success'?'Upload stopped · 1/1 confirmed saved':'Upload stopped · Save uncertain; check /uploads · 0/1 confirmed saved'
   expect(action.mock.calls[0]![0]).toBe(message)
   await f.router.push(origin)
   expect(f.wrapper.text()).toContain(message)
   expect(f.requests.filter(r=>r.method==='POST')).toHaveLength(1)
   expect(f.requests.filter(r=>r.method==='PATCH'&&r.url.includes('action=rename'))).toHaveLength(1)
  }finally{f.wrapper.unmount()}
 })
 it('does not tell the user zero files were saved when rename already committed',async()=>{
  const f=await setup()
  try{
   expect(f.destinations.has('/uploads/committed.txt')).toBe(true)
   f.store.cancelUpload();f.ack.resolve(new Response(null,{status:200}));await f.run
   await f.router.push(origin)
   expect.soft(action.mock.calls[0]![0]).not.toBe('Upload stopped · 0/1 saved')
   expect.soft(f.wrapper.text()).not.toContain('0/1 saved')
  }finally{f.wrapper.unmount()}
 })
 it('cancel after acknowledged completion cannot retroactively roll back success',async()=>{
  const f=await setup()
  try{
   f.ack.resolve(new Response(null,{status:200}));await f.run;f.store.cancelUpload();await nextTick()
   expect(f.store.upload).toMatchObject({cancelled:false,active:false,completed:1})
   expect(f.requests.filter(r=>r.method==='DELETE')).toHaveLength(0)
   expect(action.mock.calls[0]![0]).toBe('Upload complete · committed.txt')
  }finally{f.wrapper.unmount()}
 })
 it('cancellation before final save never claims uncertain or confirmed publication',async()=>{
  const f=await setup(1,true)
  try {
   f.store.cancelUpload();f.ack.resolve(new Response(null,{status:204,headers:{'Upload-Offset':'1'}}));await f.run
   expect(f.store.upload).toMatchObject({cancelled:true,active:false,completed:0,saveUncertain:false})
   expect(f.destinations.size).toBe(0)
   expect(f.requests.filter(r=>r.url.includes('action=rename'))).toHaveLength(0)
   expect(action.mock.calls[0]![0]).toBe('Upload stopped · 0/1 confirmed saved')
   await f.router.push(origin);expect(f.wrapper.text()).toContain('Upload stopped · 0/1 confirmed saved')
  }finally{f.wrapper.unmount()}
 })
 it('counts the confirmed current file without starting remaining batch work',async()=>{
  const f=await setup(2)
  try {
   f.store.cancelUpload();f.ack.resolve(new Response(null,{status:200}));await f.run
   expect(f.store.upload).toMatchObject({cancelled:true,active:false,completed:1,count:2,saveUncertain:false})
   expect(f.requests.filter(r=>r.method==='POST')).toHaveLength(1)
   expect(f.destinations.has('/uploads/remaining.txt')).toBe(false)
   expect(action.mock.calls[0]![0]).toBe('Upload stopped · 1/2 confirmed saved')
  }finally{f.wrapper.unmount()}
 })
 it('blocks replacement during pending cancellation and gives explicit retry a fresh stage',async()=>{
  const f=await setup()
  try{
   f.store.cancelUpload()
   const n=f.requests.length
   await f.store.uploadFiles([new File(['y'],'retry.txt')],origin)
   expect(f.requests).toHaveLength(n)
   f.ack.reject(new TypeError('late'));await f.run
   await f.store.uploadFiles([new File(['y'],'retry.txt')],origin)
   expect(f.store.upload).toMatchObject({cancelled:false,active:false,completed:1,destination:'/elsewhere'})
   const posts=f.requests.filter(r=>r.method==='POST');expect(posts).toHaveLength(2);expect(posts[0]!.url).not.toBe(posts[1]!.url)
   expect(f.destinations.has('/uploads/committed.txt')).toBe(true)
   expect(f.destinations.has('/elsewhere/retry.txt')).toBe(true)
  }finally{f.wrapper.unmount()}
 })
})
