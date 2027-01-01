import {spawn} from "node:child_process";
import {createServer} from "node:http";
import {mkdir,mkdtemp,readFile,rm,writeFile} from "node:fs/promises";
import {join,resolve} from "node:path";
import {tmpdir} from "node:os";
import {setTimeout as delay} from "node:timers/promises";
import assert from "node:assert/strict";

const project=new URL("../../",import.meta.url);
const fixture=JSON.parse(await readFile(new URL("tools/visual/fixtures/reference-state.json",project),"utf8"));
const extension=resolve(process.argv[2]||"artifacts/milestone3/package/extension");
const output=resolve(process.argv[3]||"artifacts/milestone3.1.3");
const chromeProfile=await mkdtemp(join(tmpdir(),"vezru-mini-visual-"));
await mkdir(output,{recursive:true});
const pages=new Set(["transfers","single","library","folders","settings"]);
const html=`<!doctype html><html lang="en" data-mode="mini"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><link rel="stylesheet" href="/extension/app.css"></head><body><div id="app"></div><div class="sr-only" aria-live="polite" id="announcer"></div><script type="module" src="/harness.js"></script></body></html>`;
const harness=`import {mount} from "/extension/ui.js";
const data=await fetch('/fixture.json').then(response=>response.json());
const params=new URLSearchParams(location.search),theme=params.get('theme')==='light'?'light':'dark',view=params.get('view')||'transfers';
document.documentElement.dataset.theme=theme;document.documentElement.dataset.interfaceSize=params.get('size')||'standard';
const folders=['Videos','Audio','Images','Documents','Archives','Programs','Other'].map((name,index)=>({id:index+1,name,label:'Vezru / '+name,path:'D:/Vezru/'+name}));
let jobs=data.jobs.map(job=>({...job,generation:'1',destination:'Vezru / Downloads',origin:'example.org',integrity:job.state==='Complete'?'ChecksumMatched':'Pending',actions:job.state==='Transferring'?['Pause','Cancel']:job.state==='Paused'?['Resume','Discard']:job.state==='Complete'?['Reveal']:job.state==='Deferred'?['Start']:[]}));
const preferences={theme,interfaceSize:params.get('size')||'standard',autoMini:false,videoEnabled:true,videoOverlay:true,videoPopup:true,videoDiagnostics:false,videoExcludedSites:[]};
const bridge={subscribe(callback){queueMicrotask(()=>callback({type:'connection',state:'online',data:{folders,engineVersion:'fixture'}}));},async call(command,args={}){
 if(command==='getPreferences')return {...preferences};
 if(command==='setPreference'){preferences[args.key]=args.value;return {...preferences};}
 if(command==='list'){const listed=args.scope==='complete'?jobs.filter(job=>job.state==='Complete'):args.scope==='transfers'?jobs.filter(job=>job.state!=='Complete'):jobs;return {jobs:listed,total:listed.length,sequence:'1',aggregate:{active:2,paused:1,queued:0,attention:0,rate:data.totalBytesPerSecond}};}
 if(command==='details')return jobs.find(job=>String(job.id)===String(args.job));
 if(command==='getVideoDiagnostics')return {enabled:false,record:null};
 if(command==='preview')return {name:data.newDownload.filename,size:data.newDownload.size};
 if(command==='act'){const job=jobs.find(item=>String(item.id)===String(args.job));if(job)job.state=args.action==='Pause'?'Paused':args.action==='Resume'?'Transferring':args.action==='Start'?'Transferring':job.state;return {};}
 if(command==='addFolder')return {cancelled:true};
 return {};
 }};
mount(document.querySelector('#app'),{mode:'mini',bridge,initialView:view==='single'?'transfers':view,initialJob:'',folders,clock:()=>new Date(data.nowLocal),visual:true,newDownload:params.get('view')==='new'?data.newDownload:undefined});
document.documentElement.dataset.ready='true';`;
const server=createServer(async(request,response)=>{
 const url=new URL(request.url,"http://127.0.0.1");
 try{
  if(url.pathname==='/'){response.writeHead(200,{'content-type':'text/html; charset=utf-8'}).end(html);return;}
  if(url.pathname==='/harness.js'){response.writeHead(200,{'content-type':'text/javascript'}).end(harness);return;}
  if(url.pathname==='/fixture.json'){response.writeHead(200,{'content-type':'application/json'}).end(JSON.stringify(fixture));return;}
  const match=/^\/extension\/([a-z]+\.(?:js|css))$/.exec(url.pathname);
  if(match){const body=await readFile(join(extension,match[1]));response.writeHead(200,{'content-type':match[1].endsWith('.css')?'text/css':'text/javascript'}).end(body);return;}
  response.writeHead(404).end();
 }catch(error){response.writeHead(500).end(String(error));}
});
await new Promise(resolveServer=>server.listen(0,'127.0.0.1',resolveServer));
const debugPort=server.address().port+1;
const chrome=spawn(process.env.VEZRU_CHROME||'C:/Program Files/Google/Chrome/Application/chrome.exe',['--headless=new','--disable-gpu','--no-first-run','--disable-background-networking','--disable-sync',`--remote-debugging-port=${debugPort}`,`--user-data-dir=${chromeProfile}`,'about:blank'],{windowsHide:true,stdio:'ignore'});
try{
 let target;
 for(let attempt=0;attempt<150&&!target;attempt++){try{[target]=await(await fetch(`http://127.0.0.1:${debugPort}/json/list`)).json();}catch{await delay(100);}}
 assert.ok(target,'Chrome debugging endpoint unavailable');
 const socket=new WebSocket(target.webSocketDebuggerUrl);await new Promise((resolveSocket,reject)=>{socket.onopen=resolveSocket;socket.onerror=reject;});
 let serial=0;const pending=new Map();socket.onmessage=event=>{const message=JSON.parse(event.data);const item=pending.get(message.id);if(item){pending.delete(message.id);message.error?item.reject(Error(message.error.message)):item.resolve(message.result);}};
 const cdp=(method,params={})=>new Promise((resolveCdp,reject)=>{const id=++serial;pending.set(id,{resolve:resolveCdp,reject});socket.send(JSON.stringify({id,method,params}));});
 await cdp('Runtime.enable');
 async function evaluate(expression){const result=await cdp('Runtime.evaluate',{expression,returnByValue:true,awaitPromise:true});if(result.exceptionDetails)throw Error(result.exceptionDetails.exception?.description||result.exceptionDetails.text);return result.result.value;}
 async function navigate(view,theme,size='standard'){
  await cdp('Emulation.setDeviceMetricsOverride',{width:460,height:320,deviceScaleFactor:1,mobile:false});
  const url=`http://127.0.0.1:${server.address().port}/?view=${view}&theme=${theme}&size=${size}&t=${serial}`;
  await cdp('Page.navigate',{url});
  for(let attempt=0;attempt<150;attempt++){if(await evaluate(`document.documentElement.dataset.ready==='true'&&location.href===${JSON.stringify(url)}`)){await delay(180);return;}await delay(30);}
  assert.fail('Mini fixture failed to render.');
 }
 for(const theme of ['dark','light'])for(const view of ['transfers','single','folders','settings']){
  await navigate(view,theme);
  if(view==='transfers'){
   let rows=false;for(let attempt=0;attempt<30;attempt++){rows=await evaluate("[...document.querySelectorAll('article h3')].some(node=>node.title==='Kivu at Dawn.mp4')&&[...document.querySelectorAll('article h3')].some(node=>node.title==='Rain in Kigali.wav')");if(rows)break;await delay(50);}
   assert.ok(rows,`transfer fixture did not render: ${await evaluate('document.body.innerText')}`);
  }
  if(view==='single'){
   await evaluate("[...document.querySelectorAll('article')].find(row=>row.getAttribute('aria-label')==='Kivu at Dawn.mp4')?.querySelector('.mini-detail-link')?.click()");
   await delay(80);
   assert.ok(await evaluate("document.body.innerText.includes('Back to Transfers')&&[...document.querySelectorAll('article h3')].some(node=>node.title==='Kivu at Dawn.mp4')"),await evaluate('document.body.innerText'));
   await evaluate("document.querySelector('[aria-label^=\"More actions for\"]')?.click()");
   await delay(80);
   assert.ok(await evaluate("document.body.innerText.includes('Duplicate payload discarded')&&document.body.innerText.includes('8.4 MB')"),`known discarded payload is visible in transfer details: ${await evaluate('document.body.innerText')}`);
  }
  if(view==='folders')assert.ok(await evaluate("document.body.innerText.includes('Add approved folder')&&document.querySelectorAll('.folder-row').length===7"));
  if(view==='settings'){
   assert.ok(await evaluate("document.body.innerText.includes('Detect videos automatically')&&document.body.innerText.includes('Connection & diagnostics')&&document.body.innerText.includes('Save data')"));
   await evaluate("[...document.querySelectorAll('.setting-row')].find(row=>row.firstElementChild.textContent.includes('Save data'))?.scrollIntoView({block:'center'})");
   await delay(80);
  }
  assert.ok(await evaluate('document.documentElement.scrollWidth<=innerWidth'),`${view} has horizontal overflow`);
  const screenshot=await cdp('Page.captureScreenshot',{format:'png'});
  await writeFile(join(output,`mini-${view}-${theme}.png`),Buffer.from(screenshot.data,'base64'));
 }
 for(const theme of ['dark','light'])for(const size of ['compact','standard','large']){
  await navigate('transfers',theme,size);
  const font=await evaluate('getComputedStyle(document.documentElement).fontSize');
  assert.equal(font,({compact:'13px',standard:'14px',large:'16px'})[size]);
 }
 await navigate('transfers','dark');
 await evaluate("document.querySelector('.mini-menu>summary').click()");
 assert.ok(await evaluate("document.querySelector('.mini-menu').open&&[...document.querySelectorAll('.mini-menu-item')].some(item=>item.textContent==='Settings')"));
 socket.close();
 console.log('Built-package Mini manager rendered queue, single transfer, Folders and Settings in both themes at 460x320; all three interface sizes and menu navigation passed.');
}finally{
 server.close();if(chrome.exitCode===null)chrome.kill();await delay(250);
 if(chromeProfile.startsWith(join(tmpdir(),'vezru-mini-visual-')))await rm(chromeProfile,{recursive:true,force:true,maxRetries:5,retryDelay:200}).catch(()=>{});
}
