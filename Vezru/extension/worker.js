const own = chrome.runtime.getURL("");
const views = new Set();
const awaiting = new Map();
let host, handshake, serial = 0, idle, reconnect, attempts = 0, aggregate = {active:0,pending:0};
let miniWindow;
let miniOpening;
let miniBoundsTimer;
const videoCandidates = new Map();
const detectorReports = new Map();
const tabGenerations = new Map();
let latestVideoDiagnostic;
const allowed = new Set(["folders","preview","submit","list","details","act","replaceLink","pauseAll","clearHistory","reveal"]);
const popupTargets = new WeakMap();
const preferenceDefaults = Object.freeze({theme:"system",interfaceSize:"standard",preferredManager:"mini",autoMini:false,saveData:true,videoEnabled:true,videoOverlay:true,videoPopup:true,videoDiagnostics:false,videoExcludedSites:[]});
let preferencesInit;
let preferenceWrites = Promise.resolve();
let legacyManagerPending=false;
let diagnosticsEnabled=false;

function hostname(value) {
  if(typeof value!=="string")return "";
  try { const url = new URL(value.includes("://") ? value : `https://${value}`); return ["http:","https:"].includes(url.protocol) ? url.hostname.toLowerCase() : ""; }
  catch { return ""; }
}
function pageKind(value){
  try{const url=new URL(value);if(url.hostname.endsWith("youtube.com")){if(url.pathname.startsWith("/shorts/"))return "short-video";if(url.pathname==="/watch")return "video-watch";if(url.pathname==="/")return "video-home";return "video-site";}return "website";}catch{return "restricted";}
}
function diagnosticFor(target,access,report,reason){
  if(!diagnosticsEnabled){latestVideoDiagnostic=undefined;return;}
  latestVideoDiagnostic={extensionVersion:chrome.runtime.getManifest().version,pageType:target?pageKind(target.url):"restricted",accessState:access?"allowed":"withheld",detectorReady:report?.ready===true,playerCount:Number.isSafeInteger(report?.playerCount)?report.playerCount:0,eligibleFileCount:Number.isSafeInteger(report?.eligibleFileCount)?report.eligibleFileCount:0,elapsedMs:Number.isFinite(report?.elapsedMs)?Math.max(0,Math.min(60000,Math.round(report.elapsedMs))):0,reasonCode:String(reason||report?.reasonCode||"checking").slice(0,48),updatedAt:Date.now()};
  publish({type:"videoDiagnosticUpdated"});
}
function normalizePreferences(value={}) {
  const result = {...preferenceDefaults};
  if (["system","light","dark"].includes(value.theme)) result.theme=value.theme;
  if (["compact","standard","large"].includes(value.interfaceSize)) result.interfaceSize=value.interfaceSize;
  if (["mini","full"].includes(value.preferredManager)) result.preferredManager=value.preferredManager;
  for (const key of ["autoMini","saveData","videoEnabled","videoOverlay","videoPopup","videoDiagnostics"]) if (typeof value[key]==="boolean") result[key]=value[key];
  if (Array.isArray(value.videoExcludedSites)) result.videoExcludedSites=[...new Set(value.videoExcludedSites.map(hostname).filter(Boolean))].slice(0,200);
  return result;
}
function loadPreferences() {
  if (!preferencesInit) preferencesInit=(async()=>{
    const saved=await chrome.storage.local.get([...Object.keys(preferenceDefaults),"videoSites"]);
    const value=normalizePreferences(saved);
    diagnosticsEnabled=value.videoDiagnostics===true;
    const missing=Object.keys(preferenceDefaults).some(key=>saved[key]===undefined);
    if (missing || JSON.stringify(saved.videoExcludedSites||[])!==JSON.stringify(value.videoExcludedSites)) await chrome.storage.local.set(value);
    const migration=await chrome.storage.local.get("legacyPreferredManagerPending");
    if(migration.legacyPreferredManagerPending===undefined){legacyManagerPending=saved.preferredManager===undefined;await chrome.storage.local.set({legacyPreferredManagerPending:legacyManagerPending});}
    else legacyManagerPending=migration.legacyPreferredManagerPending===true;
    if(Object.hasOwn(saved,"videoSites"))await chrome.storage.local.remove("videoSites");
    return value;
  })().catch(error=>{preferencesInit=undefined;throw error;});
  return preferencesInit;
}
function savePreferences(patch) {
  const write=preferenceWrites.then(async()=>{
    const current=await loadPreferences();
    const next=normalizePreferences({...current,...patch});
    diagnosticsEnabled=next.videoDiagnostics===true;
    const saved=Object.fromEntries(Object.keys(patch).map(key=>[key,next[key]]));
    if(Object.hasOwn(patch,"preferredManager")){saved.legacyPreferredManagerPending=false;legacyManagerPending=false;}
    await chrome.storage.local.set(saved);
    preferencesInit=Promise.resolve(next);
    return next;
  });
  preferenceWrites=write.catch(()=>{});
  return write;
}
async function permittedOrigin(origin) {
  return /^https?:\/\//i.test(origin||"") && await chrome.permissions.contains({origins:[origin.replace(/\/$/,"")+"/*"]});
}
async function videoPolicy(sender) {
  const prefs=await loadPreferences();
  let page,top;
  try { page=new URL(sender?.url||"");top=new URL(sender?.tab?.url||sender?.url||""); } catch { return {eligible:false,enabled:false,reason:"restricted"}; }
  if (!sender?.tab?.id || !["http:","https:"].includes(page.protocol) || !["http:","https:"].includes(top.protocol)) return {eligible:false,enabled:false,reason:"restricted"};
  const granted=await permittedOrigin(page.origin);
  const excluded=prefs.videoExcludedSites.includes(page.hostname.toLowerCase())||prefs.videoExcludedSites.includes(top.hostname.toLowerCase());
  const enabled=prefs.videoEnabled && granted && !excluded;
  return {eligible:true,enabled,globalEnabled:prefs.videoEnabled,overlay:prefs.videoOverlay,popup:prefs.videoPopup,diagnostics:prefs.videoDiagnostics,excluded,site:top.hostname.toLowerCase(),reason:!prefs.videoEnabled?"disabled":excluded?"excluded":!granted?"chrome-access":""};
}
async function popupTarget(view) {
  try {
    const window=await chrome.windows.getLastFocused({populate:true,windowTypes:["normal"]});
    const tab=window.tabs?.find(item=>item.active&&item.id!==undefined);
    if (!tab?.url) return null;
    const url=new URL(tab.url);
    if (!["http:","https:"].includes(url.protocol)) return null;
    return {tabId:tab.id,windowId:window.id,url:tab.url,origin:url.origin,hostname:url.hostname.toLowerCase(),generation:tabGenerations.get(tab.id)||0};
  } catch { return null; }
}
async function currentTarget(target){
  const current=target&&await chrome.tabs.get(target.tabId).catch(()=>null);
  return !!current?.url&&current.url===target.url&&(tabGenerations.get(target.tabId)||0)===target.generation;
}
async function sendDetectorRequest(target,type,timeout=1800){
  let timer;
  try{
    return await Promise.race([
      chrome.tabs.sendMessage(target.tabId,{type},{frameId:0}),
      new Promise((_,reject)=>{timer=setTimeout(()=>reject({code:"DetectorTimeout",message:"The video detector did not respond."}),timeout);})
    ]);
  }finally{clearTimeout(timer);}
}
async function ensureDetector(target){
  if(!await currentTarget(target))return {ok:false,reasonCode:"stale-target"};
  if(!await permittedOrigin(target.origin))return {ok:false,reasonCode:"chrome-access"};
  const type="vezruDetectorProbe";
  try{return await sendDetectorRequest(target,type);}
  catch(error){
    if(error?.code==="DetectorTimeout")return {ok:false,reasonCode:"no-response"};
    if(!await currentTarget(target)||!await permittedOrigin(target.origin))return {ok:false,reasonCode:"target-or-access-changed"};
    try{
      await chrome.scripting.executeScript({target:{tabId:target.tabId,frameIds:[0]},files:["video.js"]});
      const recovered=await sendDetectorRequest(target,type,2400);
      return {...recovered,recoveredByInjection:true};
    }catch{return {ok:false,reasonCode:"injection-failed"};}
  }
}
async function reconcileOpenDocuments() {
  const prefs=await loadPreferences(),tabs=await chrome.tabs.query({windowType:"normal"});
  for(const tab of tabs){
    if(tab.id===undefined||!/^https?:\/\//i.test(tab.url||""))continue;
    let page;try{page=new URL(tab.url);}catch{continue;}
    const eligible=prefs.videoEnabled&&!prefs.videoExcludedSites.includes(page.hostname.toLowerCase())&&await permittedOrigin(page.origin);
    if(eligible)await chrome.scripting.executeScript({target:{tabId:tab.id,allFrames:true},files:["video.js"]}).catch(()=>{});
    else await chrome.tabs.sendMessage(tab.id,{type:"vezruDisable"}).catch(()=>{});
  }
}

function send(view, message) { try { view.postMessage(message); } catch { views.delete(view); } }
function publish(message) { for (const view of views) send(view,message); }
function badge() {
  chrome.action.setBadgeText({text: aggregate.active ? String(aggregate.active) : ""}).catch(() => {});
}
function idleCheck() {
  clearTimeout(idle);
  if (!views.size && !aggregate.active && !aggregate.pending && host && !awaiting.size) {
    idle = setTimeout(() => {
      if (!views.size && !aggregate.active && !aggregate.pending && !awaiting.size) {
        const port = host; host = undefined; handshake = undefined; port?.disconnect();
      }
    }, 10000);
  }
}
function native(command, args = {}) {
  if (!host || awaiting.size >= 32) return Promise.reject({code:"Disconnected",message:"The Windows host is unavailable or busy."});
  const id = (serial++).toString(36);
  return new Promise((resolve,reject) => {
    const timer = setTimeout(() => {
      awaiting.delete(id);
      reject({code:"Uncertain",message:"The result is uncertain. Reconnect and check the job before trying again."});
    }, 15000);
    awaiting.set(id,{resolve,reject,timer});
    host.postMessage({...args, command, id});
  });
}
function waitForHostRestart(port, timeout=3000) {
  if(!port||host!==port)return Promise.resolve(true);
  return new Promise(resolve=>{
    let timer;
    const done=()=>{clearTimeout(timer);port.onDisconnect.removeListener(done);resolve(host!==port);};
    timer=setTimeout(done,timeout);
    port.onDisconnect.addListener(done);
    if(host!==port)done();
  });
}
async function updateBadge() {
  try {
    const {aggregate: next} = await native("list",{scope:"transfers"});
    aggregate = next; badge(); idleCheck();
  } catch {}
}
function connect() {
  if (handshake) return handshake;
  const port = chrome.runtime.connectNative("com.vezru.host");
  host = port;
  port.onMessage.addListener(message => {
    if (host !== port) return;
    if (message.type === "ack") {
      const pending = awaiting.get(message.id);
      if (pending) {
        awaiting.delete(message.id); clearTimeout(pending.timer);
        if (message.ok) pending.resolve(message.data); else pending.reject(message.error);
      }
      idleCheck();
    } else if (message.type === "event" || message.type === "resync") {
      publish(message);
      if (message.type === "resync" || message.job?.state !== "Transferring") void updateBadge();
    }
  });
  port.onDisconnect.addListener(() => {
    const failure = chrome.runtime.lastError?.message || "";
    if (host !== port) return;
    const work = aggregate.active + aggregate.pending;
    host = undefined; handshake = undefined; aggregate = {active:0,pending:0}; badge();
    const missing = /not found|forbidden|not registered|access to the specified/i.test(failure);
    const message = missing ? "Windows host not registered for this extension ID." : "Windows host disconnected.";
    for (const pending of awaiting.values()) {
      clearTimeout(pending.timer);
      pending.reject({code:missing?"MissingHost":"Uncertain",message:missing?message:"The host disconnected. Reconnect and check the queue before repeating an action."});
    }
    awaiting.clear();
    publish({type:"connection",state:"offline",message});
    if (!missing && (work || views.size) && attempts < 3) {
      clearTimeout(reconnect);
      reconnect = setTimeout(() => connect().catch(() => {}), 500 * (2 ** attempts++));
    }
  });
  handshake = native("hello",{version:1}).then(result => {
    attempts = 0;
    void loadPreferences().then(prefs=>native("setTransferMode",{adaptiveRanges:!prefs.saveData,saveData:prefs.saveData})).catch(()=>{});
    publish({type:"connection",state:"online",data:result});
    void updateBadge();
    return result;
  }).catch(error => {
    publish({type:"connection",state:"offline",message:error.message});
    throw error;
  });
  return handshake;
}

async function openManager(view = "transfers", token) {
  return openMini(undefined,false,view,token);
}

async function openMini(job, automatic = false, view = "transfers", token) {
  if (miniOpening) return miniOpening;
  miniOpening = (async () => {
    const route=own+"mini.html"+(token?"#draft="+encodeURIComponent(token):view&&view!=="transfers"?"#"+view:"");
    await chrome.storage.session.set({miniSelected:job?String(job):"",miniView:view||"transfers"});
    if (miniWindow === undefined) {
      const existing = (await chrome.windows.getAll({populate:true,windowTypes:["popup"]})).find(window => window.type === "popup" && window.tabs?.some(tab => tab.url?.startsWith(own+"mini.html")));
      if (existing?.id !== undefined) miniWindow = existing.id;
    }
    if (miniWindow !== undefined) {
      try {
        const current = await chrome.windows.get(miniWindow,{populate:true});
        const tab=current.tabs?.find(item=>item.url?.startsWith(own+"mini.html"));
        if(current.type!=="popup"||!tab)throw Error("Mini manager identity changed.");
        const miniSubscribers=[...views].filter(subscriber=>subscriber.sender?.tab?.id===tab.id);
        for (const subscriber of miniSubscribers) send(subscriber,{type:"miniNavigate",view:view||"transfers",job:job?String(job):"",token:token||""});
        if(!miniSubscribers.length&&(token||view&&view!=="transfers"))await chrome.tabs.update(tab.id,{url:route});
        if (!automatic && current.state === "minimized") await chrome.windows.update(current.id,{focused:true,state:"normal"});
        else if (!automatic) await chrome.windows.update(current.id,{focused:true});
        return current.id;
      } catch { miniWindow = undefined; }
    }
    const saved = (await chrome.storage.local.get("miniBounds")).miniBounds || {};
    const bounds=[saved.left,saved.top,saved.width,saved.height];
    const valid=Number.isFinite(bounds[0])&&Number.isFinite(bounds[1])&&Number.isFinite(bounds[2])&&Number.isFinite(bounds[3])&&bounds[2]>=320&&bounds[3]>=200&&bounds[2]<=1600&&bounds[3]<=1200;
    const created = await chrome.windows.create({url:route,type:"popup",width:valid?saved.width:460,height:valid?saved.height:320,...(valid?{left:saved.left,top:saved.top}:{}),focused:true});
    miniWindow = created.id;
    return created.id;
  })().finally(() => { miniOpening = undefined; });
  return miniOpening;
}
chrome.windows.onRemoved.addListener(id => { if (miniWindow === id) miniWindow = undefined; });

function trusted(sender) {
  if (sender?.id !== chrome.runtime.id || typeof sender.url !== "string") return false;
  try {
    const url = new URL(sender.url);
    return url.hostname === chrome.runtime.id && ["/manager.html","/popup.html","/mini.html"].includes(url.pathname) && url.protocol === "chrome-extension:";
  } catch { return false; }
}
function safeDraft(raw) {
  if (typeof raw !== "string" || raw.length > 8192) return false;
  try { const url = new URL(raw); return ["http:","https:"].includes(url.protocol) && !url.username && !url.password; } catch { return false; }
}
function videoFilename(title,format) {
  const extensions={MP4:"mp4",M4V:"m4v",WEBM:"webm",OGG:"ogg",OGV:"ogv",QUICKTIME:"mov",MOV:"mov",MPEG:"mpeg",MPG:"mpg",AVI:"avi","X-MSVIDEO":"avi","X-MATROSKA":"mkv",MKV:"mkv",WMV:"wmv",FLV:"flv","3GPP":"3gp"};
  let name=String(title||"Video").replace(/[<>:"/\\|?*\u0000-\u001f\u007f]/g," ").replace(/\s+/g," ").trim().replace(/[. ]+$/g,"").slice(0,150)||"Video";
  if(!/\.(mp4|m4v|webm|ogv|ogg|mov|mkv|mpeg|mpg|avi|3gp|wmv|flv|ts)$/i.test(name)){const extension=extensions[String(format||"").toUpperCase()];if(extension)name+=`.${extension}`;}
  return name;
}
let draftsTail = Promise.resolve();
function withDrafts(operation) {
  const next = draftsTail.then(async () => {
    const saved = (await chrome.storage.session.get("drafts")).drafts || {};
    for (const [token,draft] of Object.entries(saved)) if (draft.expires <= Date.now()) delete saved[token];
    const value = operation(saved);
    await chrome.storage.session.set({drafts:saved});
    return value;
  });
  draftsTail = next.catch(() => {});
  return next;
}
chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({id:"download-with-vezru",title:"Download with Vezru",contexts:["link","audio","video","image"],targetUrlPatterns:["http://*/*","https://*/*"]}, () => void chrome.runtime.lastError);
  });
});
async function reconcileVideoDetector() {
  const existing=await chrome.scripting.getRegisteredContentScripts();
  const old=existing.filter(script=>script.id.startsWith("vezru-video-")&&script.id!=="vezru-video-auto").map(script=>script.id);
  if(old.length)await chrome.scripting.unregisterContentScripts({ids:old});
  const current=existing.find(script=>script.id==="vezru-video-auto");
  const expected={id:"vezru-video-auto",matches:["http://*/*","https://*/*"],js:["video.js"],allFrames:true,runAt:"document_idle",persistAcrossSessions:true};
  if(current&&(JSON.stringify(current.matches)!==JSON.stringify(expected.matches)||!current.allFrames||current.js?.[0]!=="video.js"))await chrome.scripting.unregisterContentScripts({ids:[current.id]});
  const after=current&&JSON.stringify(current.matches)===JSON.stringify(expected.matches)&&current.allFrames&&current.js?.[0]==="video.js";
  if(!after)await chrome.scripting.registerContentScripts([expected]);
  await loadPreferences();
}
chrome.runtime.onInstalled.addListener(()=>{void reconcileVideoDetector().then(reconcileOpenDocuments).catch(error=>console.warn("[Vezru] Video detector setup failed.",String(error?.message||"setup error").slice(0,100)));});
chrome.runtime.onStartup.addListener(()=>{void reconcileVideoDetector().then(reconcileOpenDocuments).catch(error=>console.warn("[Vezru] Video detector setup failed.",String(error?.message||"setup error").slice(0,100)));});
chrome.storage.onChanged.addListener((changes,area)=>{
  if(area!=="local")return;
  preferencesInit=undefined;
  const keys=Object.keys(changes);
  if(keys.some(key=>Object.hasOwn(preferenceDefaults,key)))publish({type:"preferencesChanged"});
  if(keys.some(key=>["videoEnabled","videoOverlay","videoPopup","videoDiagnostics","videoExcludedSites"].includes(key)))void reconcileOpenDocuments();
  if(changes.videoDiagnostics?.newValue===false){latestVideoDiagnostic=undefined;publish({type:"videoDiagnosticUpdated"});}
});
chrome.permissions.onRemoved.addListener(removed=>{
  const origins=new Set(removed.origins||[]),frames=new Map();
  for(const [key,item] of videoCandidates){
    if(origins.has(item.origin+"/*")){const id=item.tab+":"+item.frame;frames.set(id,{tab:item.tab,frame:item.frame});videoCandidates.delete(key);}
    else if(item.frameOrigin&&origins.has(item.frameOrigin+"/*"))videoCandidates.delete(key);
  }
  for(const {tab,frame} of frames)void chrome.tabs.sendMessage(tab,{type:"vezruPolicyChanged"},{frameId:frame}).catch(()=>{});
  publish({type:"videoCandidate"});
});
chrome.runtime.onMessage.addListener((message,sender,respond)=>{
  if(!message||typeof message!=="object"||!sender?.tab?.id||typeof sender.url!=="string")return;
  let page;try{page=new URL(sender.url);}catch{return;}
  if(!["http:","https:"].includes(page.protocol))return;
  void (async()=>{
    if(message.type==="vezruVideoPolicy"){respond(await videoPolicy(sender));return;}
    if(message.type==="vezruVideoRemoved"||message.type==="vezruEmbeddedRemoved"){
      const frame=sender.frameId??0;
      videoCandidates.delete(sender.tab.id+":"+frame+(message.type==="vezruEmbeddedRemoved"?":embed:":":")+String(message.id||""));
      publish({type:"videoCandidate",tab:sender.tab.id,origin:page.origin});respond({ok:true});return;
    }
    const policy=await videoPolicy(sender);
    if(!policy.enabled){respond({ok:false,code:policy.reason||"DetectionDisabled"});return;}
    const frame=sender.frameId??0, documentId=sender.documentId||"legacy";
    if(message.type==="vezruDetectorStatus"){
      const state=message.state||{},reason=String(state.reasonCode||"unknown").replace(/[^a-z0-9-]/gi,"").slice(0,48)||"unknown";
      const report={ready:state.ready===true,playerCount:Number.isSafeInteger(state.playerCount)?Math.max(0,Math.min(1000,state.playerCount)):0,eligibleFileCount:Number.isSafeInteger(state.eligibleFileCount)?Math.max(0,Math.min(1000,state.eligibleFileCount)):0,elapsedMs:Number.isFinite(state.elapsedMs)?Math.max(0,Math.min(60000,Math.round(state.elapsedMs))):0,reasonCode:reason,documentId,frameToken:String(message.frameToken||"").slice(0,80),origin:page.origin,tab:sender.tab.id,frame,generation:tabGenerations.get(sender.tab.id)||0,updatedAt:Date.now()};
      detectorReports.set(sender.tab.id+":"+frame,report);while(detectorReports.size>80)detectorReports.delete(detectorReports.keys().next().value);
      diagnosticFor({url:sender.tab.url||sender.url},true,report,reason);respond({ok:true});
    }else if(message.type==="vezruEmbeddedFrame"&&typeof message.id==="string"&&typeof message.frameOrigin==="string"){
      let embedded;try{embedded=new URL(message.frameOrigin);}catch{return;}
      if(!["http:","https:"].includes(embedded.protocol)||embedded.origin!==message.frameOrigin||embedded.origin===page.origin){respond({ok:false});return;}
      const key=sender.tab.id+":"+frame+":embed:"+message.id;
      if(message.visible===false)videoCandidates.delete(key);
      else videoCandidates.set(key,{label:String(message.label||`Embedded player · ${embedded.hostname}`).slice(0,120),origin:page.origin,topOrigin:sender.tab.url?new URL(sender.tab.url).origin:page.origin,frameOrigin:embedded.origin,frameToken:message.frameToken,tab:sender.tab.id,frame,documentId,id:message.id,classification:"embedded",reason:"This embedded player needs separate site permission for detection."});
      publish({type:"videoCandidate",tab:sender.tab.id,origin:page.origin});respond({ok:true});
    }else if(message.type==="vezruEmbeddedRemoved"&&typeof message.id==="string"){
      videoCandidates.delete(sender.tab.id+":"+frame+":embed:"+message.id);publish({type:"videoCandidate",tab:sender.tab.id,origin:page.origin});respond({ok:true});
    }else if(message.type==="vezruVideoState"&&typeof message.id==="string"&&message.id.length<64&&typeof message.label==="string"&&["direct","pending","embedded","streaming","blob","unsupported","restricted"].includes(message.classification)){
      const key=sender.tab.id+":"+frame+":"+message.id;
      if(message.visible===false){videoCandidates.delete(key);}else{
        const source=safeDraft(message.url)?message.url:undefined;
        const entry={url:source,label:message.label.slice(0,120),origin:page.origin,topOrigin:sender.tab.url?new URL(sender.tab.url).origin:page.origin,frameToken:message.frameToken,tab:sender.tab.id,frame,documentId,generation:tabGenerations.get(sender.tab.id)||0,id:message.id,classification:message.classification,reason:String(message.reason||"").slice(0,160),format:String(message.format||"").slice(0,24),resolution:String(message.resolution||"").slice(0,24)};
        videoCandidates.set(key,entry);
      }
      while(videoCandidates.size>80)videoCandidates.delete(videoCandidates.keys().next().value);
      publish({type:"videoCandidate",tab:sender.tab.id,origin:page.origin});respond({ok:true});
    }else if(message.type==="vezruVideoRemoved"&&typeof message.id==="string"){
      videoCandidates.delete(sender.tab.id+":"+frame+":"+message.id);publish({type:"videoCandidate",tab:sender.tab.id,origin:page.origin});respond({ok:true});
    }else if(message.type==="vezruVideoDiagnostic"){
      const safeEvent=String(message.event||"unknown").slice(0,48),safeReason=String(message.reason||"").slice(0,80);
      console.debug("[Vezru video]",{event:safeEvent,classification:String(message.classification||"").slice(0,24),reason:safeReason,frame});respond({ok:true});
    }else if(message.type==="vezruVideoSelect"&&typeof message.id==="string"&&safeDraft(message.url)){
      const key=sender.tab.id+":"+frame+":"+message.id,item=videoCandidates.get(key),target=new URL(message.url);
      if(!item||item.documentId!==documentId||item.frameToken!==message.frameToken||item.classification!=="direct"||item.url!==target.href){respond({ok:false,code:"StaleCandidate"});return;}
      const token=crypto.randomUUID();await withDrafts(saved=>{saved[token]={url:target.href,expires:Date.now()+60000,popup:false,filename:videoFilename(item.label,item.format),format:item.format,resolution:item.resolution,isVideo:true};});await openManager("transfers",token);respond({ok:true});
    }
  })().catch(()=>{console.warn("[Vezru] Video message could not be processed.");try{respond({ok:false,code:"VideoMessageFailed"});}catch{}});return true;
});
chrome.tabs.onRemoved.addListener(id=>{for(const [key,value] of videoCandidates)if(value.tab===id)videoCandidates.delete(key);for(const [key,value] of detectorReports)if(value.tab===id)detectorReports.delete(key);tabGenerations.delete(id);});
chrome.tabs.onUpdated.addListener((id,change)=>{if(change.url){tabGenerations.set(id,(tabGenerations.get(id)||0)+1);for(const [key,value] of videoCandidates)if(value.tab===id)videoCandidates.delete(key);for(const [key,value] of detectorReports)if(value.tab===id)detectorReports.delete(key);}});
chrome.contextMenus.onClicked.addListener((info,tab) => {
  const selected = info.linkUrl || info.srcUrl;
  if (info.menuItemId !== "download-with-vezru" || !safeDraft(selected)) return;
  void (async () => {
    const token = crypto.randomUUID();
    await withDrafts(saved => {
      if (Object.keys(saved).length >= 8) delete saved[Object.keys(saved)[0]];
      saved[token] = {url:selected,expires:Date.now()+60000,popup:false};
    });
    if (chrome.action.openPopup) {
      await withDrafts(saved => { if (saved[token]) saved[token].popup = true; });
      try {
        await chrome.action.openPopup(tab?.windowId === undefined ? undefined : {windowId:tab.windowId});
        publish({type:"draftReady"});
        return;
      } catch {
        await withDrafts(saved => { if (saved[token]) saved[token].popup = false; });
      }
    }
    await openManager("transfers",token);
  })().catch(() => {});
});

chrome.runtime.onConnect.addListener(view => {
  if(view.name==="vezru-legacy-manager"){
    if(!trusted(view.sender)||new URL(view.sender.url).pathname!=="/manager.html"){view.disconnect();return;}
    const senderTab=view.sender.tab,sourceUrl=view.sender.url;
    view.onMessage.addListener(message=>{
      const selected=["transfers","library","folders","settings"].includes(message?.view)?message.view:"transfers";
      const token=typeof message?.token==="string"&&/^[\w-]{1,80}$/.test(message.token)?message.token:undefined;
      void openMini(undefined,false,selected,token).then(async()=>{
        if(senderTab?.id===undefined)return;
        const current=await chrome.tabs.get(senderTab.id).catch(()=>null);
        if(current?.url===sourceUrl&&current.url.startsWith(own+"manager.html"))await chrome.tabs.remove(senderTab.id).catch(()=>{});
      }).catch(()=>{});
      view.disconnect();
    });
    return;
  }
  if (view.name !== "vezru-view-v1" || !trusted(view.sender) || views.size >= 12) { view.disconnect(); return; }
  const path = new URL(view.sender.url).pathname;
  const popup = path === "/popup.html";
  if(popup)popupTargets.set(view,popupTarget(view));
  views.add(view); clearTimeout(idle);
  view.onDisconnect.addListener(() => { views.delete(view); idleCheck(); });
  view.onMessage.addListener(message => {
    if (!message || typeof message !== "object" || typeof message.id !== "string" || message.id.length > 64 || JSON.stringify(message).length > 12000) return;
    void (async () => {
      const action = message.command;
      const args = message.args || {};
      let data;
      if (action === "draft") {
        data = await withDrafts(saved => {
          const token = popup ? Object.keys(saved).find(id => saved[id].popup) : String(args.token || "");
          const draft = saved[token];
          if (!draft || draft.popup !== popup) return null;
          delete saved[token]; return {url:draft.url,filename:draft.filename,format:draft.format,resolution:draft.resolution,isVideo:draft.isVideo===true};
        });
      } else if (action === "openManager") {
        await openManager(args.view === "settings" ? "settings" : "transfers");
      } else if (action === "openMini") {
        await openMini(args.job);
        data = true;
      } else if (action === "addFolder") {
        await connect();const port=host;data=await native("pickFolder");if(data?.reconnect&&!await waitForHostRestart(port))throw {code:"HostRestart",message:"The folder was approved, but the Windows host did not restart yet. Reconnect before using it."};
      } else if(action==="openFolder") {
        if(!Number.isSafeInteger(args.id)||args.id<1||args.id>23)throw {code:"InvalidFolder",message:"Choose an approved Vezru folder."};
        await connect();data=await native("openFolder",{folder:args.id});
      } else if(action==="setFolder") {
        if(!["Videos","Audio","Images","Documents","Archives","Programs","Other"].includes(args.category)||!Number.isSafeInteger(args.id)||args.id<1||args.id>23)throw {code:"InvalidFolder",message:"Choose an approved Vezru folder."};
        await connect();const port=host;data=await native("setFolder",{category:args.category,folder:args.id});if(data?.reconnect&&!await waitForHostRestart(port))throw {code:"HostRestart",message:"The mapping was saved, but the Windows host did not restart yet. Reconnect to load it."};
      } else if(action==="resetFolder") {
        if(!["Videos","Audio","Images","Documents","Archives","Programs","Other"].includes(args.category))throw {code:"InvalidFolder",message:"Choose a Vezru folder category."};
        await connect();const port=host;data=await native("resetFolder",{category:args.category});if(data?.reconnect&&!await waitForHostRestart(port))throw {code:"HostRestart",message:"The mapping was reset, but the Windows host did not restart yet. Reconnect to load it."};
      } else if (action === "getPreferences") {
        data={...(await loadPreferences()),legacyPreferredManagerPending:legacyManagerPending};
      } else if(action==="getVideoDiagnostics") {
        const prefs=await loadPreferences();data={enabled:prefs.videoDiagnostics===true,record:prefs.videoDiagnostics===true?latestVideoDiagnostic||null:null};
      } else if (action === "setPreference") {
        const key=String(args.key||"");
        if(!["theme","interfaceSize","preferredManager","autoMini","saveData","videoEnabled","videoOverlay","videoPopup","videoDiagnostics"].includes(key))throw {code:"InvalidPreference",message:"That setting is unavailable."};
        if(key==="theme"&&! ["system","light","dark"].includes(args.value))throw {code:"InvalidPreference",message:"Choose System, Light or Dark."};
        if(key==="interfaceSize"&&! ["compact","standard","large"].includes(args.value))throw {code:"InvalidPreference",message:"Choose Compact, Standard or Large."};
        if(key==="preferredManager"&&! ["mini","full"].includes(args.value))throw {code:"InvalidPreference",message:"Choose Mini or Full tab."};
        if(key!=="theme"&&key!=="interfaceSize"&&key!=="preferredManager"&&typeof args.value!=="boolean")throw {code:"InvalidPreference",message:"Choose an on or off value."};
        data=await savePreferences({[key]:args.value});
        if(key==="saveData"&&host)void native("setTransferMode",{adaptiveRanges:!data.saveData,saveData:data.saveData}).catch(()=>{});
      } else if (action === "excludeSite") {
        const target=popup?await popupTargets.get(view):null,site=hostname(String(args.hostname||""));
        if(!target||site!==target.hostname)throw {code:"InvalidSite",message:"The site is no longer the page that opened this popup."};
        const prefs=await loadPreferences(),excluded=new Set(prefs.videoExcludedSites);
        if(args.excluded===true)excluded.add(site);else excluded.delete(site);
        data=await savePreferences({videoExcludedSites:[...excluded]});
      } else if (action === "manageExcludedSites") {
        const prefs=await loadPreferences();
        if(args.remove!==undefined){const site=hostname(String(args.remove));if(!site||!prefs.videoExcludedSites.includes(site))throw {code:"InvalidSite",message:"That excluded site was not found."};data=await savePreferences({videoExcludedSites:prefs.videoExcludedSites.filter(value=>value!==site)});}
        else {const site=hostname(String(args.hostname||""));if(!site)throw {code:"InvalidSite",message:"Enter a website hostname or URL."};if(!prefs.videoExcludedSites.includes(site))data=await savePreferences({videoExcludedSites:[...prefs.videoExcludedSites,site]});else data=prefs;}
      } else if (action === "miniBounds") {
        const {left,top,width,height}=args;
        if([left,top,width,height].every(Number.isFinite)&&width>=320&&height>=200&&width<=1600&&height<=1200) await chrome.storage.local.set({miniBounds:{left,top,width,height}});
        data=true;
      } else if (action === "resetMiniBounds") {
        await chrome.storage.local.remove("miniBounds");data=true;
      } else if (action === "videoCandidates") {
        const target=popup?await popupTargets.get(view):null,prefs=await loadPreferences();
        if(!target){data={items:[],show:false,restrictedPage:true};}
        else {
        if(!await currentTarget(target))throw {code:"StaleTarget",message:"The page that opened this popup has changed. Close and reopen Vezru."};
        const access=await permittedOrigin(target.origin),excluded=prefs.videoExcludedSites.includes(target.hostname),enabled=prefs.videoEnabled&&!excluded&&access;
        let report=detectorReports.get(target.tabId+":0");
        let recovery={};
        if(enabled&&!report){recovery=await ensureDetector(target);report=detectorReports.get(target.tabId+":0")||(recovery.ready===true?recovery:undefined);}
        const visible=[...videoCandidates.values()].filter(item=>item.tab===target.tabId&&item.topOrigin===target.origin&&item.generation===target.generation),seenSources=new Set(),items=[];
        for(const item of visible){if(item.classification==="direct"&&item.url){if(seenSources.has(item.url))continue;seenSources.add(item.url);}items.push({label:item.label,id:item.id,classification:item.classification,reason:item.reason,format:item.format,resolution:item.resolution,frame:item.frame,documentId:item.documentId,frameOrigin:item.frameOrigin,downloadable:item.classification==="direct"&&!!item.url});}
        for(const item of items)if(item.frameOrigin)item.permissionGranted=await permittedOrigin(item.frameOrigin);
        const reasonCode=!prefs.videoEnabled?"global-disabled":excluded?"site-excluded":!access?"chrome-access":report?.ready?report.reasonCode:recovery.reasonCode||"starting";
        diagnosticFor(target,access,report,reasonCode);
        data={items,enabled,show:prefs.videoPopup,permissionRequired:!access,detectionDisabled:!prefs.videoEnabled,excluded,site:target.hostname,detectorReady:report?.ready===true,detectorReason:reasonCode,playerCount:report?.playerCount||0,eligibleFileCount:report?.eligibleFileCount||0,elapsedMs:report?.elapsedMs||0};
        }
      } else if (action === "selectVideo") {
        const target=popup?await popupTargets.get(view):null;
        const tab=target&&await chrome.tabs.get(target.tabId).catch(()=>null);
        const item=[...videoCandidates.values()].find(value=>value.tab===target?.tabId&&value.topOrigin===target?.origin&&value.id===String(args.id));
        if(!item||item.generation!==target?.generation||item.classification!=="direct"||!item.url||!tab?.url||new URL(tab.url).origin!==item.topOrigin||!await permittedOrigin(item.origin))throw {code:"StaleCandidate",message:"That video is no longer available. Reopen the popup to refresh its details."};
        let current;try{current=await chrome.tabs.sendMessage(target.tabId,{type:"vezruValidateVideo",id:item.id,frameToken:item.frameToken},item.documentId?{documentId:item.documentId}:{frameId:item.frame});}catch{throw {code:"StaleCandidate",message:"That player has changed or closed. Reopen the popup to refresh its details."};}
        if(!current?.ok||current.url!==item.url)throw {code:"StaleCandidate",message:"That video's source changed. Reopen the popup to refresh its details."};
        const token=crypto.randomUUID();await withDrafts(saved=>{saved[token]={url:item.url,expires:Date.now()+60000,popup:true,filename:videoFilename(item.label,item.format),format:item.format,resolution:item.resolution,isVideo:true};});
        data={token};publish({type:"draftReady"});
      } else if (action === "reconnect") {
        attempts = 0; clearTimeout(reconnect); data = await connect();
      } else if (allowed.has(action)) {
        await connect(); data = await native(action,args);
        if (data?.aggregate) { aggregate = data.aggregate; badge(); }
        if (action === "submit" && !args.deferred) {
          const preferences = await loadPreferences();
          if (preferences.autoMini === true) void openMini(data?.id,true);
        }
        if (["submit","act","pauseAll","replaceLink"].includes(action)) void updateBadge();
      } else throw {code:"InvalidCommand",message:"Unknown extension command."};
      send(view,{type:"reply",id:message.id,ok:true,data});
    })().catch(error => {
      const code=String(error?.code||"Disconnected").slice(0,40),command=String(message.command||"unknown").slice(0,40);
      console.warn("[Vezru] Extension command failed.",{command,code});
      send(view,{type:"reply",id:message.id,ok:false,error:{code,message:error.message || "Vezru is unavailable. Reconnect and try again."}});
    });
  });
  try {
    connect().then(data => send(view,{type:"connection",state:"online",data})).catch(error => send(view,{type:"connection",state:"offline",message:error.message}));
  } catch (error) {
    send(view,{type:"connection",state:"offline",message:error.message || "The Windows host is unavailable."});
  }
});
