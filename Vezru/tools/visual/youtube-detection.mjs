import {spawn} from "node:child_process";
import {fileURLToPath} from "node:url";
import {mkdir,mkdtemp,rm,writeFile} from "node:fs/promises";
import {join} from "node:path";
import {tmpdir} from "node:os";
import assert from "node:assert/strict";
import {setTimeout as delay} from "node:timers/promises";

const extension=process.env.VEZRU_TEST_EXTENSION||fileURLToPath(new URL("../../artifacts/milestone3/package/extension",import.meta.url));
const output=fileURLToPath(new URL("../../artifacts/milestone3.1.3/",import.meta.url));await mkdir(output,{recursive:true});
const profile=await mkdtemp(join(tmpdir(),"vezru-youtube-test-"));
const chrome=spawn(process.env.VEZRU_CHROME||"C:/Program Files/Google/Chrome/Application/chrome.exe",[
  "--headless=new","--disable-gpu","--no-first-run","--disable-component-update","--disable-sync","--enable-unsafe-extension-debugging",
  "--remote-debugging-pipe",`--user-data-dir=${profile}`,"about:blank"
],{windowsHide:true,stdio:["ignore","ignore","ignore","pipe","pipe"]});
try{
  let id=0,partial="";const pending=new Map();
  chrome.stdio[4].on("data",chunk=>{partial+=chunk.toString();const messages=partial.split(String.fromCharCode(0));partial=messages.pop();for(const line of messages){let message;try{message=JSON.parse(line);}catch{continue;}const entry=pending.get(message.id);if(!entry)continue;pending.delete(message.id);message.error?entry.reject(Error(message.error.message)):entry.resolve(message.result);}});
  const cdp=(method,params={},sessionId)=>new Promise((resolve,reject)=>{const key=++id;pending.set(key,{resolve,reject});chrome.stdio[3].write(JSON.stringify({id:key,method,params,sessionId})+String.fromCharCode(0));});
  const extensionInfo=await cdp("Extensions.loadUnpacked",{path:extension});
  assert.ok(extensionInfo.id,"Chrome did not load the packaged extension.");
  async function workerInfo(){
    const worker=(await cdp("Target.getTargets")).targetInfos.find(item=>item.type==="service_worker"&&item.url.includes("/worker.js"));
    if(!worker)return {worker:false};
    const session=await cdp("Target.attachToTarget",{targetId:worker.targetId,flatten:true});
    const result=await cdp("Runtime.evaluate",{expression:"Promise.all([chrome.permissions.contains({origins:['https://www.youtube.com/*']}),chrome.scripting.getRegisteredContentScripts()]).then(([allowed,registered])=>({allowed,registered:registered.map(item=>({id:item.id,matches:item.matches,allFrames:item.allFrames,js:item.js}))}))",returnByValue:true,awaitPromise:true},session.sessionId);
    return result.result.value;
  }
  let extensionWorker;
  for(let attempt=0;attempt<50;attempt++){extensionWorker=(await cdp("Target.getTargets")).targetInfos.find(item=>item.type==="service_worker"&&item.url.endsWith("/worker.js"));if(extensionWorker)break;await delay(100);}
  assert.ok(extensionWorker,"The packaged extension service worker did not start in the isolated profile; the YouTube result would not be a valid extension test.");
  const page=await cdp("Target.createTarget",{url:"https://www.youtube.com/"});
  const attached=await cdp("Target.attachToTarget",{targetId:page.targetId,flatten:true});
  const evaluate=async expression=>{const result=await cdp("Runtime.evaluate",{expression,returnByValue:true,awaitPromise:true},attached.sessionId);if(result.exceptionDetails)throw Error(result.exceptionDetails.exception?.description||result.exceptionDetails.text);return result.result.value;};
  await cdp("Page.enable",{},attached.sessionId);
  await cdp("Runtime.enable",{},attached.sessionId);
  await cdp("Page.navigate",{url:"https://www.youtube.com/"},attached.sessionId);
  let loaded=false;
  for(let attempt=0;attempt<180;attempt++){loaded=await evaluate("location.hostname==='www.youtube.com' && document.readyState==='complete'").catch(()=>false);if(loaded)break;await delay(250);}
  if(!loaded){console.log("LIVE YOUTUBE TEST BLOCKED: YouTube did not finish loading in the isolated profile within 45 seconds.");}
  else {
  const report=[];
  async function snapshot(label){
    await delay(1400);
    let pageState=await evaluate("({pageType:location.pathname.startsWith('/shorts/')?'shorts':location.pathname==='/watch'?'watch':location.pathname==='/'?'home':'other',path:location.pathname,players:[...document.querySelectorAll('video')].map(v=>({ready:v.readyState,srcKind:v.currentSrc.startsWith('blob:')?'blob':v.currentSrc?'http':'empty',visible:!!v.getClientRects().length})),overlays:document.querySelectorAll('[data-vezru-video-overlay]').length})");
    if(pageState.overlays){
      const point=await evaluate("(()=>{const h=document.querySelector('[data-vezru-video-overlay]'),r=h.getBoundingClientRect();return {x:r.x+16,y:r.y+16}})()");
      await cdp("Input.dispatchMouseEvent",{type:"mouseMoved",x:point.x,y:point.y},attached.sessionId);await delay(120);
      const overlay=await evaluate("(()=>{const h=document.querySelector('[data-vezru-video-overlay]');if(!h)return null;const r=h.getBoundingClientRect(),hit=document.elementFromPoint(r.x+16,r.y+16);return {visible:h.dataset.vezruVisible,width:r.width,height:r.height,z:getComputedStyle(h).zIndex,hit:hit===h||h.contains(hit)}})()");
      pageState={...pageState,overlay};
      if(label==="direct-watch"||label==="shorts"){
        const image=await cdp("Page.captureScreenshot",{format:"png"},attached.sessionId);
        await writeFile(join(output,`youtube-${label}-overlay.png`),Buffer.from(image.data,"base64"));
      }
    }
    const worker=await workerInfo();
    const popup=await cdp("Target.createTarget",{url:`chrome-extension://${extensionInfo.id}/popup.html`,background:true});
    const popupTarget=(await cdp("Target.getTargets")).targetInfos.find(item=>item.targetId===popup.targetId);
    const popupSession=await cdp("Target.attachToTarget",{targetId:popupTarget.targetId,flatten:true});
    let text="";for(let i=0;i<40;i++){const state=await cdp("Runtime.evaluate",{expression:"typeof chrome!=='undefined'&&document.body?document.body.innerText:''",returnByValue:true},popupSession.sessionId);text=state.result.value||"";if(text.includes("Videos on this page")||text.includes("Downloads"))break;await delay(100);}
    const offered=await cdp("Runtime.evaluate",{expression:"[...document.querySelectorAll('.video-candidate-row button')].some(button=>button.textContent.trim()==='Download')",returnByValue:true},popupSession.sessionId);
    report.push({label,page:pageState,worker:{worker:worker.worker,allowed:worker.allowed,registered:worker.registered.map(item=>({id:item.id,allFrames:item.allFrames,js:item.js}))},popup:{hasVideoSection:text.includes("Videos on this page"),reportsUnavailable:text.includes("Detection is unavailable"),reportsConnectionFailure:text.includes("Couldn’t connect to this page"),reportsNoDirectFile:text.includes("not supported"),offersDirectDownload:offered.result.value}});
    await cdp("Target.closeTarget",{targetId:popup.targetId});
  }
  await snapshot("home");
  const watch="https://www.youtube.com/watch?v=aqz-KE-bpKQ";
  await cdp("Page.navigate",{url:watch},attached.sessionId);
  await delay(6000);await snapshot("direct-watch");
  await cdp("Page.navigate",{url:"https://www.youtube.com/"},attached.sessionId);await delay(5000);
  const href=await evaluate("document.querySelector('a[href^=\"/watch?v=\"]')?.href||''");
  if(href){await evaluate("document.querySelector('a[href^=\"/watch?v=\"]')?.click()");await delay(5000);await snapshot("in-page-watch-click");await cdp("Page.goBack",{},attached.sessionId).catch(()=>{});await delay(2500);await snapshot("back");}
  await cdp("Page.navigate",{url:"https://www.youtube.com/shorts/aqz-KE-bpKQ"},attached.sessionId);await delay(5000);await snapshot("shorts");
  console.log(JSON.stringify(report,null,2));
  }
}finally{
  if(chrome.exitCode===null)chrome.kill();await delay(250);
  if(profile.startsWith(join(tmpdir(),"vezru-youtube-test-")))await rm(profile,{recursive:true,force:true,maxRetries:5,retryDelay:200}).catch(()=>{});
}
