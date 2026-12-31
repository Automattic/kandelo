import {readFileSync} from 'node:fs';
import {MessageChannel} from 'node:worker_threads';
import {describe,expect,it,vi} from 'vitest';
import {NodeComputer, internals} from '../src/owner/node/computer';
import {KandeloImageFs} from '../../images/vfs/lib/kandelo-image-fs';
async function image() {
 // Plain image bytes; the kernel worker owns the live filesystem.
 const fs=KandeloImageFs.create();
 for(const dir of ['/etc','/tmp','/root'])fs.mkdir(dir,0o755);
 fs.writeFile('/etc/hosts',new TextEncoder().encode('127.0.0.1 localhost\n'),0o644);
 return fs.saveImage();
}
function fixture() {return new Uint8Array(readFileSync(new URL('./fixtures/tcp-state-observation.wasm',import.meta.url))).buffer;}
async function pair() {
 const output={server:'',client:'',stderr:''};const decoder=new TextDecoder();
 const server=new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024, onStdout:(_,b)=>{output.server+=decoder.decode(b);}, onStderr:(_,b)=>{output.stderr+=decoder.decode(b);} }, { remoteNetwork:{role:'host'} });
 const {port1,port2}=new MessageChannel();
 const client=new NodeComputer({ maxProgramMemoryBytes: 256 * 1024 * 1024, onStdout:(_,b)=>{output.client+=decoder.decode(b);}, onStderr:(_,b)=>{output.stderr+=decoder.decode(b);} }, { remoteNetwork:{role:'joiner',peer:{port:port2,maxPayload:32,maxControlBytes:65536}} });
 try {await server.start({ from: await image() });await Promise.all([internals(server).attachRemotePeer({port:port1,maxPayload:32,maxControlBytes:65536}),client.start({ from: await image() })]);}
 catch(error){await Promise.all([server.destroy(),client.destroy()]);throw error;}
 return {server,client,output,close:()=>Promise.all([server.destroy(),client.destroy()])};
}
describe('ordinary guest TCP through dedicated Node kernel workers',()=>{
 it('preserves asynchronous connect, explicit bind, 256 KiB stream bytes, and half-close replies',async()=>{
  const p=await pair();
  try {
   const server=p.server.spawn(fixture(),['tcp-state-observation','server']).then(({ exit }) => exit);
   await vi.waitFor(async()=>expect((await internals(p.client).remoteNetworkSnapshot()).tcpListeners.some(l=>l.port===18087)).toBe(true));
   const client=p.client.spawn(fixture(),['tcp-state-observation','client']).then(({ exit }) => exit);
   expect(await Promise.all([server,client])).toEqual([0,0]);
   expect(p.output.stderr).toBe(''); expect(p.output.server).toContain('accepted 10.89.0.2:18187');
   expect(p.output.server).toContain('server drained 256 KiB before FIN and replied');
   expect(p.output.client).toContain('nonblocking bound guest TCP sent 256 KiB, half-closed, and received reply then EOF');
  }finally{await p.close();}
 },60000);
 it('reports a remote refusal as ECONNREFUSED to nonblocking and blocking connects',async()=>{
  const p=await pair();
  try {
   expect(await (await p.client.spawn(fixture(),['tcp-state-observation','refused-client'])).exit).toBe(0);
   expect(p.output.client).toContain('refused remote connect reports ECONNREFUSED');expect(p.output.stderr).toBe('');
  }finally{await p.close();}
 },60000);
 it('reports a peer-worker disconnect as ECONNRESET to the accepted guest socket',async()=>{
  const p=await pair();
  try {
   const server=p.server.spawn(fixture(),['tcp-state-observation','reset-server']).then(({ exit }) => exit);
   await vi.waitFor(async()=>expect((await internals(p.client).remoteNetworkSnapshot()).tcpListeners.some(l=>l.port===18087)).toBe(true));
   const client=p.client.spawn(fixture(),['tcp-state-observation','reset-client']).then(({ exit }) => exit); void client.catch(()=>{});
   await vi.waitFor(()=>expect(p.output.client).toContain('reset client connected'));
   await vi.waitFor(()=>expect(p.output.server).toContain('reset payload delivered'));
   // A graceful destroy() first tears down the guest processes, so the kernel
   // closes their sockets and the peer correctly reads an orderly EOF, as on
   // Linux when a process exits. A vanished peer is a different event: end
   // the joiner's kernel-worker realm without that teardown, so its segment
   // link disappears with the connection still open.
   await (internals(p.client) as unknown as {terminateWorker():Promise<number>}).terminateWorker();
   expect(await server).toBe(0);
   expect(p.output.server).toContain('accepted guest observes ECONNRESET');expect(p.output.stderr).toBe('');
  }finally{await p.close();}
 },60000);
});
