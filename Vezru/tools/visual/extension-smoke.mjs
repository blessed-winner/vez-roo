import {spawn} from "node:child_process";
import {createServer} from "node:http";
import {mkdtemp,mkdir,readFile,rm,writeFile} from "node:fs/promises";
import {fileURLToPath} from "node:url";
import {join} from "node:path";
import {tmpdir} from "node:os";
import assert from "node:assert/strict";
import {setTimeout as delay} from "node:timers/promises";

const profile=await mkdtemp(join(tmpdir(),"vezru-package-smoke-"));
const extension=process.env.VEZRU_TEST_EXTENSION||fileURLToPath(new URL("../../artifacts/milestone3/package/extension",import.meta.url));
const output=process.env.VEZRU_TEST_OUTPUT||fileURLToPath(new URL("../../artifacts/milestone3.1.3/",import.meta.url));
await mkdir(output,{recursive:true});
const website=createServer((request,response)=>{
 if(request.url==="/video"){response.writeHead(200,{"content-type":"text/html; charset=utf-8"}).end('<!doctype html><title>Fixture</title><video controls style="position:fixed;left:80px;top:70px;width:360px;height:203px" src="/fixture.mp4"></video>');return;}
 if(request.url==="/fixture.mp4"){response.writeHead(200,{"content-type":"video/mp4","content-length":"8"}).end(Buffer.from("VEZRUTST"));return;}
 response.writeHead(404).end();
});
await new Promise(resolve=>website.listen(0,"127.0.0.1",resolve));
const chrome=spawn(process.env.VEZRU_CHROME||"C:/Program Files/Google/Chrome/Application/chrome.exe",["--headless=new","--disable-gpu","--no-first-run","--disable-background-networking","--disable-component-update","--disable-sync","--host-resolver-rules=MAP * 127.0.0.1","--remote-debugging-pipe","--enable-unsafe-extension-debugging",`--user-data-dir=${profile}`,"about:blank"],{windowsHide:true,stdio:["ignore","ignore","ignore","pipe","pipe"]});
const pending=new Map();let serial=0,partial="";
chrome.on("exit",()=>{for(const item of pending.values())item.reject(Error("Chrome exited"));pending.clear();});
chrome.stdio[4].on("data",chunk=>{partial+=chunk.toString();const lines=partial.split(String.fromCharCode(0));partial=lines.pop();for(const line of lines){let message;try{message=JSON.parse(line);}catch{continue;}if(message.method==="Runtime.exceptionThrown")console.error("Chrome exception",message.params.exceptionDetails.exception?.description||message.params.exceptionDetails.text);if(message.method==="Runtime.consoleAPICalled"&&["error","warn"].includes(message.params.type))console.error("Chrome console",message.params.type,message.params.args.map(arg=>arg.value||arg.description).join(" "));const item=pending.get(message.id);if(!item)continue;pending.delete(message.id);message.error?item.reject(Error(message.error.message)):item.resolve(message.result);}});
const cdp=(method,params={},sessionId)=>new Promise((resolve,reject)=>{const id=++serial;const timeout=method==="Page.captureScreenshot"?45000:15000;const timer=setTimeout(()=>{pending.delete(id);reject(Error("Timed out: "+method));},timeout);pending.set(id,{resolve:value=>{clearTimeout(timer);resolve(value);},reject:error=>{clearTimeout(timer);reject(error);}});chrome.stdio[3].write(JSON.stringify({id,method,params,sessionId})+String.fromCharCode(0));});
try{
 const loaded=await cdp("Extensions.loadUnpacked",{path:extension});const extensionId=loaded.id;assert.match(extensionId,/^[a-p]{32}$/);
 const manifest=JSON.parse(await readFile(join(extension,"manifest.json"),"utf8"));assert.equal(manifest.version,"0.4.1");assert.equal(manifest.action.default_popup,"popup.html");assert.ok(!await readFile(join(extension,"mini.js")).then(()=>true).catch(()=>false),"retired Mini script should not ship");
 const workerSource=await readFile(join(extension,"worker.js"),"utf8");assert.match(workerSource,/saveData:true/,"Save data must remain enabled by default");assert.match(workerSource,/setTransferMode",\{adaptiveRanges:!prefs\.saveData,saveData:prefs\.saveData\}/,"Save data preference must reach the native engine at handshake");assert.match(workerSource,/setTransferMode",\{adaptiveRanges:!data\.saveData,saveData:data\.saveData\}/,"changing Save data must update the native engine");
 assert.equal(await readFile(join(extension,"reference-state.json")).then(()=>true).catch(()=>false),false,"visual reference fixture must stay out of the production extension package");
 let worker;
 for(let attempt=0;attempt<100;attempt++){worker=(await cdp("Target.getTargets")).targetInfos.find(item=>item.type==="service_worker"&&item.url===`chrome-extension://${extensionId}/worker.js`);if(worker)break;await delay(50);}
 assert.ok(worker,"packaged service worker did not start");
 const workerSession=(await cdp("Target.attachToTarget",{targetId:worker.targetId,flatten:true})).sessionId;
 await cdp("Runtime.enable",{},workerSession);
 let detectorRegistration;
 for(let attempt=0;attempt<60;attempt++){const result=await cdp("Runtime.evaluate",{expression:"chrome.scripting.getRegisteredContentScripts().then(items=>items.map(item=>({id:item.id,allFrames:item.allFrames,js:item.js,matches:item.matches})))",returnByValue:true,awaitPromise:true},workerSession);detectorRegistration=result.result.value?.find(item=>item.id==="vezru-video-auto");if(detectorRegistration)break;await delay(100);}
 assert.ok(detectorRegistration,"automatic content-script registration missing from package");assert.equal(detectorRegistration.js[0],"video.js");assert.equal(detectorRegistration.allFrames,true);
 const target=await cdp("Target.createTarget",{url:`http://127.0.0.1:${website.address().port}/video`});
 const pageSession=(await cdp("Target.attachToTarget",{targetId:target.targetId,flatten:true})).sessionId;
 const pageEval=async expression=>{const result=await cdp("Runtime.evaluate",{expression,returnByValue:true,awaitPromise:true},pageSession);if(result.exceptionDetails)throw Error(result.exceptionDetails.exception?.description||result.exceptionDetails.text);return result.result.value;};
 let detected;
 for(let attempt=0;attempt<60;attempt++){detected=await pageEval("({ready:!!window.__vezruVideoDetector,buttons:document.querySelectorAll('[data-vezru-video-overlay]').length,visible:document.querySelector('[data-vezru-video-overlay]')?.dataset.vezruVisible||'',video:!!document.querySelector('video')})");if(detected.buttons===1)break;await delay(100);}
 assert.equal(detected.buttons,1,`packaged detector did not create exactly one overlay: ${JSON.stringify(detected)}`);
 const reloadResult=await cdp("Runtime.evaluate",{expression:`chrome.tabs.query({url:"http://127.0.0.1:*/*"}).then(tabs=>chrome.scripting.executeScript({target:{tabId:tabs[0].id,frameIds:[0]},files:["video.js"]}).then(()=>true))`,returnByValue:true,awaitPromise:true},workerSession);
 assert.equal(reloadResult.result.value,true,"reinjecting the packaged detector is idempotent");
 assert.equal(await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length"),1,"detector reinjection must not duplicate the floating control");
 const setVideoPrefs=async value=>cdp("Runtime.evaluate",{expression:`chrome.storage.local.set(${JSON.stringify(value)}).then(()=>true)`,returnByValue:true,awaitPromise:true},workerSession);
 await setVideoPrefs({videoOverlay:false});let overlayHidden=false;for(let attempt=0;attempt<60;attempt++){overlayHidden=await pageEval("document.querySelector('[data-vezru-video-overlay]')?.dataset.vezruVisible==='false'");if(overlayHidden)break;await delay(100);}assert.equal(overlayHidden,true,"disabled floating-button preference hides the control");
 await setVideoPrefs({videoOverlay:true});let overlayRestored=false;for(let attempt=0;attempt<60;attempt++){overlayRestored=await pageEval("document.querySelector('[data-vezru-video-overlay]')?.dataset.vezruVisible==='true'");if(overlayRestored)break;await delay(100);}assert.equal(overlayRestored,true,"reenabling the floating-button preference restores the control");
 await setVideoPrefs({videoEnabled:false});await delay(250);assert.equal(await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length"),0,"disabled automatic detection removes overlays");
 let preferenceOverlays=0;await setVideoPrefs({videoEnabled:true});for(let attempt=0;attempt<60;attempt++){preferenceOverlays=await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length");if(preferenceOverlays===1)break;await delay(100);}assert.equal(preferenceOverlays,1,"automatic detection resumes and rediscovers the existing player");
 await setVideoPrefs({videoExcludedSites:["127.0.0.1"]});await delay(220);assert.equal(await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length"),0,"excluded website does not retain overlays");
 await setVideoPrefs({videoExcludedSites:[]});for(let attempt=0;attempt<60;attempt++){preferenceOverlays=await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length");if(preferenceOverlays===1)break;await delay(100);}assert.equal(preferenceOverlays,1,"removing site exclusion automatically restores detection");
 await cdp("Target.closeTarget",{targetId:worker.targetId});
 await delay(1900);
 const overlay=await pageEval("(()=>{const node=document.querySelector('[data-vezru-video-overlay]');const r=node.getBoundingClientRect();return {x:r.x+16,y:r.y+16,visible:node.shadowRoot===null}})()");assert.ok(overlay.visible);
 await cdp("Input.dispatchMouseEvent",{type:"mouseMoved",x:overlay.x,y:overlay.y},pageSession);
 const overlayShot=await cdp("Page.captureScreenshot",{format:"png"},pageSession);await writeFile(join(output,"packaged-video-overlay.png"),Buffer.from(overlayShot.data,"base64")); const streamState=await pageEval("(()=>{const v=document.createElement('video');v.title='Managed stream fixture';v.controls=true;v.style.cssText='position:fixed;left:480px;top:70px;width:360px;height:203px';v.src='blob:http://127.0.0.1/managed-stream';document.body.append(v);return true})()");assert.equal(streamState,true);
 let overlays=0;for(let attempt=0;attempt<60;attempt++){overlays=await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length");if(overlays===2)break;await delay(100);}assert.equal(overlays,2,"a detected browser-managed stream receives its own informational overlay");
 const streamBox=await pageEval("(()=>{const v=document.querySelector('video[title=\\\"Managed stream fixture\\\"]'),r=v.getBoundingClientRect();return {video:!!v,hosts:[...document.querySelectorAll('[data-vezru-video-overlay]')].map(n=>{const b=n.getBoundingClientRect();return {x:b.x,y:b.y,w:b.width,h:b.height,shown:n.dataset.vezruVisible}}),count:document.querySelectorAll('[data-vezru-video-overlay]').length}})()");assert.equal(streamBox.video,true);assert.equal(streamBox.hosts.length,2);assert.ok(streamBox.hosts.every(item=>item.w===32&&item.h===32),"both player controls render at 32 by 32 CSS pixels");
 const managedPoint=await pageEval("(()=>{const v=document.querySelector('video[title=\\\"Managed stream fixture\\\"]'),r=v.getBoundingClientRect();return {x:r.right-27,y:r.top+27}})()");await cdp("Input.dispatchMouseEvent",{type:"mouseMoved",x:managedPoint.x,y:managedPoint.y},pageSession);await delay(80);
 const streamRendered=await pageEval("(()=>{const h=[...document.querySelectorAll('[data-vezru-video-overlay]')].find(n=>n.getBoundingClientRect().left>400);if(!h)return null;const r=h.getBoundingClientRect(),hit=document.elementFromPoint(r.x+16,r.y+16);return {visible:h.dataset.vezruVisible,width:r.width,height:r.height,z:getComputedStyle(h).zIndex,hit:hit===h||h.contains(hit),x:r.x,y:r.y}})()");assert.ok(streamRendered&&streamRendered.visible==='true'&&streamRendered.width===32&&streamRendered.height===32&&streamRendered.z==='2147483647'&&streamRendered.hit,"stream overlay is rendered, topmost and hit-testable");
 const streamShot=await cdp("Page.captureScreenshot",{format:"png"},pageSession);await writeFile(join(output,"packaged-video-stream.png"),Buffer.from(streamShot.data,"base64"));
 await cdp("Input.dispatchMouseEvent",{type:"mousePressed",x:streamRendered.x+16,y:streamRendered.y+16,button:"left",clickCount:1},pageSession);await cdp("Input.dispatchMouseEvent",{type:"mouseReleased",x:streamRendered.x+16,y:streamRendered.y+16,button:"left",clickCount:1},pageSession);await delay(80);
 const streamNoDraft=await pageEval("!location.href.includes('draft=')&&document.querySelectorAll('[data-vezru-video-overlay]').length===2");assert.ok(streamNoDraft,"stream control interaction does not submit a draft or touch the Rust download workflow");
 const streamInteraction=await cdp("Page.captureScreenshot",{format:"png"},pageSession);await writeFile(join(output,"packaged-video-stream-interaction.png"),Buffer.from(streamInteraction.data,"base64"));
 await pageEval("(()=>{document.querySelector('video[title=\\\"Managed stream fixture\\\"]').remove();const v=document.createElement('video');v.title='Replacement managed stream';v.controls=true;v.style.cssText='position:fixed;left:480px;top:70px;width:360px;height:203px';v.src='blob:http://127.0.0.1/replaced-stream';document.body.append(v);return true})()");for(let attempt=0;attempt<60;attempt++){overlays=await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length");if(overlays===2)break;await delay(100);}assert.equal(overlays,2,"replaced player is detected with one overlay and the old player overlay is removed");assert.equal(await pageEval("!!document.querySelector('video[title=\\\"Replacement managed stream\\\"]')"),true,"replacement player remains connected after automatic discovery");
 const added=await pageEval("(()=>{const v=document.createElement('video');v.title='Dynamic direct fixture';v.controls=true;v.style.cssText='position:fixed;left:80px;top:330px;width:320px;height:180px';v.src='/fixture.mp4';document.body.append(v);return true})()");assert.equal(added,true);for(let attempt=0;attempt<60;attempt++){overlays=await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length");if(overlays===3)break;await delay(100);}assert.equal(overlays,3,"dynamic player insertion is observed without a manual scan");
 await pageEval("document.querySelector('video[title=\\\"Dynamic direct fixture\\\"]').remove()");for(let attempt=0;attempt<60;attempt++){overlays=await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length");if(overlays===2)break;await delay(100);}assert.equal(overlays,2,"removed player overlay is cleaned up");
 await pageEval("history.pushState({},'',location.pathname+'#second-video');dispatchEvent(new PopStateEvent('popstate'))");for(let attempt=0;attempt<60;attempt++){overlays=await pageEval("document.querySelectorAll('[data-vezru-video-overlay]').length");if(overlays===2)break;await delay(100);}assert.equal(overlays,2,"SPA navigation internally refreshes candidates without a scan control");
 await cdp("Target.activateTarget",{targetId:target.targetId});
 const sitePopup=await cdp("Target.createTarget",{url:`chrome-extension://${extensionId}/popup.html`,background:true});
 const sitePopupSession=(await cdp("Target.attachToTarget",{targetId:sitePopup.targetId,flatten:true})).sessionId;
 const sitePopupEval=async expression=>{const result=await cdp("Runtime.evaluate",{expression,returnByValue:true,awaitPromise:true},sitePopupSession);if(result.exceptionDetails)throw Error(result.result.exception?.description||result.exceptionDetails.text);return result.result.value;};
 let directOffer=false;for(let attempt=0;attempt<60;attempt++){directOffer=await sitePopupEval("document.body.innerText.includes('Videos on this page')&&[...document.querySelectorAll('.video-candidate-row')].some(row=>row.innerText.includes('Download'))").catch(()=>false);if(directOffer)break;await delay(100);}
 assert.ok(directOffer,`the packaged popup should receive direct-video state when the native host is offline: ${await sitePopupEval('document.body.innerText')}`);
 assert.equal(await sitePopupEval("document.querySelectorAll('.video-actions').length"),0,"popup removes the manual scanning menu");
 assert.ok(!(await sitePopupEval("document.body.innerText")).match(/scan page|rescan page|detect videos now|retry detection|try again/i),"popup contains no manual scan or retry wording");
 assert.ok((await sitePopupEval("document.body.innerText")).includes("Browser media stream · not supported"),"packaged popup classifies the managed stream without offering a fake download");
 assert.equal(await sitePopupEval("!![...document.querySelectorAll('.video-candidate-row')].find(row=>row.innerText.includes('Replacement managed stream'))?.querySelector('button')"),false,"the unsupported stream row has no download button");
 const unavailable=await sitePopupEval("document.body.innerText.includes('Detection is unavailable for this page.')||document.body.innerText.includes('Couldn’t connect to this page.')");
 assert.equal(unavailable,false,"native-host failure must not be shown as detector unavailability");
 await cdp("Emulation.setDeviceMetricsOverride",{width:394,height:395,deviceScaleFactor:1,mobile:false},sitePopupSession);
 const sitePopupShot=await cdp("Page.captureScreenshot",{format:"png"},sitePopupSession);await writeFile(join(output,"packaged-popup-video-dark.png"),Buffer.from(sitePopupShot.data,"base64"));
 await cdp("Target.closeTarget",{targetId:sitePopup.targetId});
 await cdp("Target.activateTarget",{targetId:target.targetId});
 await cdp("Input.dispatchMouseEvent",{type:"mouseMoved",x:150,y:140},pageSession);await delay(150);
 const clickPoint=await pageEval("(()=>{const r=document.querySelector('[data-vezru-video-overlay]').getBoundingClientRect();return {x:r.x+16,y:r.y+16}})()");
 await cdp("Input.dispatchMouseEvent",{type:"mouseMoved",x:clickPoint.x,y:clickPoint.y},pageSession);
 await cdp("Input.dispatchMouseEvent",{type:"mousePressed",x:clickPoint.x,y:clickPoint.y,button:"left",clickCount:1},pageSession);
 await cdp("Input.dispatchMouseEvent",{type:"mouseReleased",x:clickPoint.x,y:clickPoint.y,button:"left",clickCount:1},pageSession);
 let miniTarget;
 for(let attempt=0;attempt<60;attempt++){miniTarget=(await cdp("Target.getTargets")).targetInfos.find(item=>item.url.startsWith(`chrome-extension://${extensionId}/mini.html#draft=`));if(miniTarget)break;await delay(100);}
 assert.ok(miniTarget,`trusted direct-media button should open the existing Mini review; detector=${JSON.stringify(await pageEval("({button:document.querySelector('[data-vezru-video-overlay]')?.dataset.vezruVisible,classification:document.querySelector('[data-vezru-video-overlay]')?.getAttribute('data-vezru-video-overlay')})"))}; targets=${JSON.stringify((await cdp("Target.getTargets")).targetInfos.filter(item=>item.url.startsWith(`chrome-extension://${extensionId}/`)).map(item=>item.url))}`);
 const miniSession=(await cdp("Target.attachToTarget",{targetId:miniTarget.targetId,flatten:true})).sessionId;
 const miniEval=async expression=>{const result=await cdp("Runtime.evaluate",{expression,returnByValue:true,awaitPromise:true},miniSession);if(result.exceptionDetails)throw Error(result.exceptionDetails.exception?.description||result.exceptionDetails.text);return result.result.value;};
 let review=false;for(let attempt=0;attempt<60;attempt++){review=await miniEval("document.body.innerText.includes('New download')&&document.body.innerText.includes('Start download')").catch(()=>false);if(review)break;await delay(100);}
 const reply=await miniEval("new Promise(resolve=>{const port=chrome.runtime.connect({name:'vezru-view-v1'});const timer=setTimeout(()=>resolve('timeout'),1200);port.onDisconnect.addListener(()=>{clearTimeout(timer);resolve('disconnect:'+String(chrome.runtime.lastError?.message||''))});port.onMessage.addListener(message=>{if(message.type==='reply'&&message.id==='probe'){clearTimeout(timer);resolve(message)}});try{port.postMessage({id:'probe',command:'getPreferences',args:{}})}catch(error){clearTimeout(timer);resolve('post:'+error.message)}})");
 assert.ok(review,`direct media enters the existing explicit New download review; port=${JSON.stringify(reply)}; page=${await miniEval('document.body.innerText')}; url=${await miniEval('location.href')}; saved=${await miniEval("chrome.storage.session.get('drafts').then(value=>Object.keys(value.drafts||{}))")}`);
 assert.ok(!await miniEval("document.body.innerText.includes('Full manager')"));
 const shot=await cdp("Page.captureScreenshot",{format:"png"},miniSession);await writeFile(join(output,"packaged-new-download-dark.png"),Buffer.from(shot.data,"base64"));
 await cdp("Target.closeTarget",{targetId:miniTarget.targetId});await cdp("Target.closeTarget",{targetId:target.targetId});
 const popupTarget=await cdp("Target.createTarget",{url:`chrome-extension://${extensionId}/popup.html`,background:true});
 const popupSession=(await cdp("Target.attachToTarget",{targetId:popupTarget.targetId,flatten:true})).sessionId;
 const popupEval=async expression=>{const result=await cdp("Runtime.evaluate",{expression,returnByValue:true,awaitPromise:true},popupSession);if(result.exceptionDetails)throw Error(result.exceptionDetails.exception?.description||result.exceptionDetails.text);return result.result.value;};
 let footCount=0;for(let attempt=0;attempt<40;attempt++){footCount=await popupEval("document.querySelectorAll('.popup-foot button').length");if(footCount)break;await delay(100);}
 assert.equal(footCount,1,"popup offers a single manager entry point");
 const popupShot=await cdp("Page.captureScreenshot",{format:"png"},popupSession);await writeFile(join(output,"packaged-popup-dark.png"),Buffer.from(popupShot.data,"base64"));
 await popupEval("document.querySelector('.popup-foot button').click()");
 for(let attempt=0;attempt<60;attempt++){miniTarget=(await cdp("Target.getTargets")).targetInfos.find(item=>item.type==="page"&&item.url===`chrome-extension://${extensionId}/mini.html`);if(miniTarget)break;await delay(100);}
 assert.ok(miniTarget,"Open manager should create the Mini window");
 const legacy=await cdp("Target.createTarget",{url:`chrome-extension://${extensionId}/manager.html#settings`});
 let legacyClosed=false;
 for(let attempt=0;attempt<50;attempt++){const targets=(await cdp("Target.getTargets")).targetInfos;legacyClosed=!targets.some(item=>item.targetId===legacy.targetId);if(legacyClosed)break;await delay(100);}
 assert.ok(legacyClosed,"legacy manager redirects and closes only its own extension tab");
 const targets=(await cdp("Target.getTargets")).targetInfos;
 assert.ok(!targets.some(item=>item.url.startsWith(`chrome-extension://${extensionId}/manager.html`)));
 const reusedMini=targets.find(item=>item.type==="page"&&item.url.startsWith(`chrome-extension://${extensionId}/mini.html`));
 assert.ok(reusedMini,"legacy route reuses the existing Mini window");
 const reusedSession=(await cdp("Target.attachToTarget",{targetId:reusedMini.targetId,flatten:true})).sessionId;
 let settingsView=false;for(let attempt=0;attempt<80;attempt++){settingsView=(await cdp("Runtime.evaluate",{expression:"document.body.innerText.includes('Detect videos automatically')",returnByValue:true},reusedSession)).result.value;if(settingsView)break;await delay(100);}
 assert.ok(settingsView,"legacy settings link routes into Mini Settings");
 console.log("Packaged Chrome checks passed: automatic registration, idempotent injection, worker restart recovery, direct and browser-stream overlays, rendered 32px size/z-index/hit testing, stream click safety, dynamic insertion and replacement cleanup, SPA refresh, disabled button/detection and excluded-site handling, cleaned popup, host-offline review flow, and Mini routing.");
}finally{
 website.close();if(chrome.exitCode===null)chrome.kill();await delay(300);
 if(profile.startsWith(join(tmpdir(),"vezru-package-smoke-")))await rm(profile,{recursive:true,force:true,maxRetries:5,retryDelay:200}).catch(()=>{});
}
