(() => {
  const VERSION = "3.1.4";
  const KEY = "__vezruVideoDetector";
  if (window[KEY]?.version === VERSION) { window[KEY].refreshPolicy?.(); return; }
  window[KEY]?.destroy?.();

  const records = new Map();
  const frameRecords = new Map();
  const root = document.documentElement;
  let sequence=0;
  const makeId=()=>typeof crypto.randomUUID==="function"?crypto.randomUUID():`${Date.now().toString(36)}-${(++sequence).toString(36)}-${Math.random().toString(36).slice(2,10)}`;
  let observedShadows = new WeakSet();
  let frameToken = makeId();
  let observer, intersectionObserver, positionFrame = 0, reportTimer, scanStarted=performance.now(), disposed = false, lastRoute = location.href, listenersOn = false, lifecycle = new AbortController();
  let settings = {enabled:false, overlay:true, popup:true, diagnostics:false}, storageReady=false, blockedByPermission=false,policyRequest=0;
  const log = (event, fields={}) => {
    if (!settings.diagnostics) return;
    const safe = {event, frame:window === top ? "top" : "embedded", ...fields};
    try { chrome.runtime.sendMessage({type:"vezruVideoDiagnostic", ...safe}).catch(()=>{}); } catch {}
    console.debug("[Vezru video]", safe);
  };
  const send = message => { try { return chrome.runtime.sendMessage(message).catch(() => { log("message-failed", {kind:message.type}); }); } catch { log("message-failed", {kind:message.type}); return Promise.resolve(); } };
  function classify(video) {
    if (!video.isConnected) return {kind:"unsupported",reason:"Player is no longer in the page."};
    const currentSource=video.currentSrc||"";
    if(video.mediaKeys||video.webkitKeys)return {kind:"restricted",reason:"Protected media is not available for download."};
    let source = currentSource || video.getAttribute("src") || "";
    let mime = "";
    if (!source) {
      const nodes=[...video.querySelectorAll("source")].map(node=>({source:node.src||node.getAttribute("src")||"",mime:(node.type||"").split(";")[0].trim().toLowerCase()})).filter(item=>item.source);
      const selected=nodes.find(item=>item.mime.startsWith("video/")||/mpegurl|dash\+xml/.test(item.mime)||/\.(mp4|m4v|webm|ogv|ogg|mov|mkv|mpeg|mpg|avi|3gp|wmv|flv|ts)(?:$|[?#])/i.test(item.source))||nodes[0];
      source=selected?.source||"";mime=selected?.mime||"";
    }
    source ||= video.currentSrc || "";
    if (!source) return {kind:"pending",reason:"Video source is not available yet."};
    if (/^blob:/i.test(source)) return {kind:"blob",reason:"This player uses a temporary browser media stream."};
    if (/^(data|filesystem):/i.test(source)) return {kind:"restricted",reason:"This media source is not a direct downloadable URL."};
    let url;
    try { url = new URL(source, document.baseURI); } catch { return {kind:"unsupported",reason:"Video source URL is invalid."}; }
    if (!/^https?:$/.test(url.protocol) || url.username || url.password) return {kind:"restricted",reason:"Only direct HTTP or HTTPS media can be submitted."};
    const path = url.pathname.toLowerCase();
    if (/\.m3u8$/.test(path) || /mpegurl|vnd\.apple\.mpegurl/.test(mime)) return {kind:"streaming",format:"HLS",reason:"HLS streaming is not yet supported."};
    if (/\.mpd$/.test(path) || /dash\+xml/.test(mime)) return {kind:"streaming",format:"DASH",reason:"DASH streaming is not yet supported."};
    const extension = path.match(/\.([a-z0-9]{2,5})$/)?.[1];
    const supported = /^(video\/(mp4|webm|ogg|quicktime|x-matroska|mpeg|3gpp|x-msvideo)|application\/octet-stream)$/.test(mime) || /^(mp4|m4v|webm|ogv|ogg|mov|mkv|mpeg|mpg|avi|3gp|wmv|flv|ts|m2ts|m2v)$/.test(extension || "") || (video.videoWidth>0 && video.readyState>=1) || source===currentSource;
    if (!supported && !mime.startsWith("video/")) return {kind:"unsupported",reason:"The media type is not a supported direct video format."};
    return {kind:"direct",url:url.href,format:mime.startsWith("video/") ? mime.slice(6).toUpperCase() : (extension || "video").toUpperCase()};
  }
  function titleFor(video, index) {
    const nearby = video.closest("figure,[role=group],.video-container")?.querySelector("figcaption,[aria-label],h1,h2,h3");
    return (nearby?.textContent || video.getAttribute("aria-label") || video.getAttribute("title") || document.title || `Video ${index}`).trim().slice(0,120);
  }
  function overlayFor(video,id) {
    const host = document.createElement("span");
    host.setAttribute("data-vezru-video-overlay", id);
    host.style.cssText = "all:initial!important;position:fixed!important;display:block!important;width:32px!important;height:32px!important;z-index:2147483647!important;pointer-events:auto!important;";
    const shadow = host.attachShadow({mode:"closed"});
    const style = document.createElement("style");
    style.textContent = `:host{all:initial}button{all:initial;box-sizing:border-box;width:32px;height:32px;display:grid;place-items:center;border:1px solid rgba(255,255,255,.14);border-radius:7px;background:rgba(13,18,29,.84);color:#a9f2dc;box-shadow:0 2px 8px #0005;cursor:pointer;opacity:0;visibility:hidden;transition:opacity .14s ease,background .14s ease,transform .14s ease;pointer-events:auto;font:600 16px/1 system-ui,sans-serif}button[data-show="true"],button:focus-visible{opacity:1;visibility:visible}button:hover{background:#3430e8;color:#fff;transform:translateY(-1px)}button:focus-visible{outline:2px solid #a9f2dc;outline-offset:2px}button[data-kind="info"]{background:rgba(20,22,28,.82);color:#b6c2d3}span{position:absolute;right:38px;top:0;white-space:nowrap;border-radius:5px;background:#111;color:#fff;padding:5px 7px;font:12px system-ui;opacity:0;transform:translateY(-3px);pointer-events:none}button:hover+span,span[data-open="true"]{opacity:1;transform:none}`;
    const button = document.createElement("button");
    button.type = "button"; button.textContent = String.fromCodePoint(8595); button.setAttribute("aria-label","Download with Vezru"); button.title = "Download with Vezru";
    const tooltip = document.createElement("span"); tooltip.textContent = "Download with Vezru";
    shadow.append(style,button,tooltip); root.append(host);
    log("overlay-created",{count:records.size+1});
    button.addEventListener("click", event => {
      if (!event.isTrusted) return;
      const record = records.get(video);
      if (!record) return;
      const now = classify(video);
      if (now.kind !== "direct") { event.preventDefault();event.stopPropagation();tooltip.textContent=now.kind==="blob"?"Browser stream detected · Not supported yet":now.kind==="streaming"?`${now.format||"Streaming"} detected · Not supported yet`:now.kind==="pending"?"Video detected · Waiting for source":now.kind==="restricted"?"Restricted media · Not available":"Video detected · Direct file unavailable";tooltip.dataset.open="true";clearTimeout(record.tooltipTimer);record.tooltipTimer=setTimeout(()=>delete tooltip.dataset.open,2600);return; }
      send({type:"vezruVideoSelect",id:record.id,url:now.url,frameToken,documentUrl:location.href,title:record.title,format:now.format,resolution:resolution(video)});
    });
    return {host,button,tooltip};
  }
  const resolution = video => video.videoWidth > 0 && video.videoHeight > 0 ? `${video.videoWidth}\u00d7${video.videoHeight}` : "";
  function publish(record) {
    const c = record.classification;
    const item = {type:"vezruVideoState",id:record.id,label:record.title,classification:c.kind,reason:c.reason||"",format:c.format||"",resolution:resolution(record.video),frameToken,visible:record.visible===true};
    if (c.kind === "direct") item.url = c.url;
    const sent=send(item);
    log("video-classified", {classification:c.kind,reason:c.reason||"",count:records.size});
    return sent;
  }
  function place(record) {
    const {video,host,button} = record;
    if(!host||!button)return;
    if (!settings.overlay || !visiblePlayer(video)) { button.dataset.show="false";host.dataset.vezruVisible="false";if(!record.positionBlocked)log("overlay-unavailable",{reason:!settings.overlay?"overlay-disabled":"player-hidden-or-outside-viewport"});record.positionBlocked=true;return; }
    const fullscreen=document.fullscreenElement;
    if(fullscreen===video){button.dataset.show="false";return;}
    const mount=fullscreen?.contains(video)?fullscreen:root;
    if(host.parentElement!==mount)mount.append(host);
    const r = video.getBoundingClientRect();
    if (r.width < 120 || r.height < 70) { button.dataset.show="false";host.dataset.vezruVisible="false";if(!record.positionBlocked)log("overlay-unavailable",{reason:"player-too-small"});record.positionBlocked=true;return; }
    record.positionBlocked=false;
    let right = r.right - 11 - 32, topPos = r.top + 11;
    let x = Math.max(2,Math.min(innerWidth-34,right)), y=Math.max(2,Math.min(innerHeight-34,topPos));
    host.style.setProperty("pointer-events","none","important");
    const cornerHit=document.elementFromPoint(Math.min(innerWidth-1,x+15),Math.min(innerHeight-1,y+15));
    host.style.setProperty("pointer-events","auto","important");
    if(cornerHit&&cornerHit!==video&&!video.contains(cornerHit)&&!host.contains(cornerHit))x=Math.max(2,Math.min(innerWidth-34,r.left+11));
    host.style.setProperty("left",`${x}px`,"important");host.style.setProperty("top",`${y}px`,"important");
    const hovered = document.elementFromPoint(Math.min(innerWidth-1,x+15),Math.min(innerHeight-1,y+15));
    const path = hovered?.getRootNode?.() === document ? hovered : null;
    const overVideo = path === video || video.contains(path) || record.pointerInside;
    const focused = shadowActive(record);
    const visible=String(overVideo || focused || Date.now() < record.revealUntil);
    button.dataset.show=visible;host.dataset.vezruVisible=visible;
    if(record.lastVisible!==visible){record.lastVisible=visible;log("overlay-visibility",{visible,classification:record.classification.kind});}
  }
  function shadowActive(record) { return record.button.matches(":focus-visible"); }
  function visiblePlayer(video) {
    if(!video.isConnected||!video.getClientRects().length)return false;
    let element=video;
    while(element){
      if(element instanceof Element){const style=getComputedStyle(element);if(style.display==="none"||style.visibility==="hidden"||style.visibility==="collapse"||style.contentVisibility==="hidden"||Number(style.opacity)===0)return false;element=element.parentElement||element.getRootNode()?.host||null;}
      else break;
    }
    const rect=video.getBoundingClientRect();return rect.bottom>0&&rect.right>0&&rect.top<innerHeight&&rect.left<innerWidth;
  }
  function schedulePlace() { if (!positionFrame) positionFrame=requestAnimationFrame(()=>{positionFrame=0;for(const record of records.values())place(record);}); }
  function ensureOverlay(record){
    if(record.host)return;
    const overlay=overlayFor(record.video,record.id);Object.assign(record,overlay);
    record.button.addEventListener("mouseenter",()=>{record.pointerInside=true;record.button.dataset.show="true";});
    record.button.addEventListener("mouseleave",()=>{record.pointerInside=false;schedulePlace();});
  }
  function queueReport(){clearTimeout(reportTimer);reportTimer=setTimeout(reportStatus,120);}
  function statusSnapshot(){
    const visible=[...records.values()].filter(record=>record.visible===true),direct=visible.filter(record=>record.classification.kind==="direct").length;
    const pending=visible.some(record=>record.classification.kind==="pending"),blob=visible.some(record=>record.classification.kind==="blob"),stream=visible.some(record=>record.classification.kind==="streaming"),restricted=visible.some(record=>record.classification.kind==="restricted");
    const reasonCode=!visible.length?"no-player":direct?"direct-available":pending?"source-pending":blob?"browser-stream":stream?"streaming":restricted?"restricted-media":"unsupported-media";
    return {ready:settings.enabled&&!disposed,playerCount:visible.length,eligibleFileCount:direct,elapsedMs:performance.now()-scanStarted,reasonCode};
  }
  function reportStatus(){
    void send({type:"vezruDetectorStatus",frameToken,state:statusSnapshot()});
  }
  function scan(scope=root,force=false) {
    const found=[];
    if (scope instanceof HTMLVideoElement) found.push(scope);
    try { if (scope.querySelectorAll) found.push(...scope.querySelectorAll("video")); } catch {}
    for (const element of [...found]) {
      if (records.has(element)) { update(records.get(element),force); continue; }
      const classification=classify(element), id=makeId();
      const record={video:element,id,index:records.size+1,title:titleFor(element,records.size+1),classification,revealUntil:Date.now()+1800,pointerInside:false,visible:false,controller:new AbortController()};
      records.set(element,record);intersectionObserver?.observe(element);
      const signal=record.controller.signal;
      for (const event of ["loadstart","loadedmetadata","durationchange","progress","playing","canplay","emptied","error","encrypted"]) element.addEventListener(event,()=>update(record),{passive:true,signal});
      element.addEventListener("pointerenter",()=>{record.pointerInside=true;update(record);},{passive:true,signal});
      element.addEventListener("pointerleave",()=>{record.pointerInside=false;schedulePlace();},{passive:true,signal});
      if (typeof ResizeObserver === "function") { record.resize=new ResizeObserver(schedulePlace);record.resize.observe(element); }
      update(record);log("video-discovered",{count:records.size});
    }
    const hosts=[];if(scope.nodeType===1&&scope.shadowRoot)hosts.push(scope);for(const node of scope.querySelectorAll?.("*")||[])if(node.shadowRoot)hosts.push(node);
    for (const node of hosts) {
      if(observer&&!observedShadows.has(node.shadowRoot)){observedShadows.add(node.shadowRoot);observer.observe(node.shadowRoot,{subtree:true,childList:true,attributes:true,attributeFilter:["src","type","poster","controls"]});}
      scan(node.shadowRoot,force);
    }
    const frames=[];if(scope.nodeType===1&&scope.matches?.("iframe"))frames.push(scope);for(const frame of scope.querySelectorAll?.("iframe")||[])frames.push(frame);
    for(const frame of frames){
      try{
        const frameUrl=new URL(frame.src||frame.getAttribute("src")||"",document.baseURI);
        if(!/^https?:$/.test(frameUrl.protocol)||frameUrl.origin===location.origin)continue;
        if(!/(youtube|youtu\.be|vimeo|dailymotion|twitch|tiktok|player|video|media)/i.test(`${frame.title} ${frameUrl.hostname} ${frameUrl.pathname}`))continue;
        const known=frameRecords.get(frame),id=known?.id||makeId(),signature=frameUrl.origin;
        if(known?.signature===signature&&!force)continue;
        frameRecords.set(frame,{id,signature});
        void send({type:"vezruEmbeddedFrame",id,label:(frame.title||`Embedded player frame - ${frameUrl.hostname}`).slice(0,120),frameOrigin:frameUrl.origin,frameToken,visible:frame.isConnected});
        log("embedded-frame",{origin:frameUrl.origin});
      }catch{}
    }
    schedulePlace();
  }
  function update(record,force=false) {
    if (!record.video.isConnected) { remove(record); return; }
    const next=classify(record.video), old=record.classification, wasVisible=record.visible, previousResolution=record.resolution||"", nextResolution=resolution(record.video), nextTitle=titleFor(record.video,record.index);
    record.visible=visiblePlayer(record.video)||(!record.video.paused&&record.video.readyState>=2);
    if(record.visible)ensureOverlay(record);else if(record.host){record.host.remove();record.host=undefined;record.button=undefined;}
    if((!old||old.kind!==next.kind||old.url!==next.url)&&record.visible)record.revealUntil=Date.now()+1800;
    record.classification=next;record.title=nextTitle;record.resolution=nextResolution;
    if(record.button){const direct=next.kind==="direct";record.button.disabled=false;record.button.dataset.kind=direct?"direct":"info";record.button.textContent=direct?String.fromCodePoint(8595):String.fromCodePoint(8505);record.button.setAttribute("aria-label",direct?"Download with Vezru":next.kind==="blob"?"Video detected; browser stream not yet supported":next.kind==="streaming"?`${next.format||"Streaming"} video detected; not yet supported`:"Video detected; source unavailable");record.button.title=direct?"Download with Vezru":next.kind==="blob"?"Browser stream detected · Not supported yet":next.kind==="streaming"?`${next.format||"Streaming"} detected · Not supported yet`:next.kind==="pending"?"Video detected · Waiting for source":next.reason||"Video detected · Direct file unavailable";record.tooltip.textContent=record.button.title;}
    if (force || !old || wasVisible!==record.visible || old.kind!==next.kind || old.url!==next.url || previousResolution!==nextResolution || record.previousTitle!==nextTitle) publish(record);
    record.previousTitle=nextTitle;
    schedulePlace();
    queueReport();
  }
  function remove(record) { record.controller?.abort();record.resize?.disconnect();record.host?.remove();intersectionObserver?.unobserve(record.video);records.delete(record.video);void send({type:"vezruVideoRemoved",id:record.id,frameToken});queueReport(); }
  function rescan(force=false) { if(blockedByPermission||disposed||!storageReady||!settings.enabled)return;scan(root,force);for(const [video,record] of records)if(!video.isConnected)remove(record);reportStatus(); }
  function start() {
    if(disposed)disposed=false;
    if(!settings.enabled)return;
    if(!observer){observer=new MutationObserver(onMutations);observedShadows=new WeakSet();observer.observe(root,{subtree:true,childList:true,attributes:true,attributeFilter:["src","type","poster","controls"]});}
    if(!intersectionObserver&&typeof IntersectionObserver==="function")intersectionObserver=new IntersectionObserver(entries=>{for(const entry of entries){const record=records.get(entry.target);if(record)update(record);}});
    scan(root);
    reportStatus();
    if(listenersOn)return;listenersOn=true;
    const signal=lifecycle.signal;
    addEventListener("scroll",schedulePlace,{capture:true,signal});addEventListener("resize",schedulePlace,{passive:true,signal});addEventListener("fullscreenchange",schedulePlace,{capture:true,signal});
    addEventListener("pointermove",event=>{for(const record of records.values()){const r=record.video.getBoundingClientRect();record.pointerInside=event.clientX>=r.left&&event.clientX<=r.right&&event.clientY>=r.top&&event.clientY<=r.bottom;}schedulePlace();},{passive:true,signal});
    const route=(destination=location.href)=>{if(destination!==lastRoute){lastRoute=destination;for(const record of [...records.values()])remove(record);for(const known of frameRecords.values())void send({type:"vezruEmbeddedRemoved",id:known.id,frameToken});frameRecords.clear();frameToken=makeId();setTimeout(rescan,0);}};
    addEventListener("hashchange",()=>route(),{signal});addEventListener("popstate",()=>route(),{signal});addEventListener("pageshow",()=>rescan(),{signal});
    if(window.navigation?.addEventListener)window.navigation.addEventListener("navigate",event=>route(event.destination?.url||location.href),{signal});
  }
  function onMutations(changes) {
    let changed=false;
    for(const mutation of changes){
      if(mutation.type==="attributes"){
        const target=mutation.target,video=target instanceof HTMLVideoElement?target:target.closest?.("video");
        if(video){const record=records.get(video);if(record)update(record);else scan(video);}
        else scan(target);
        changed=true;
      }
      for(const node of mutation.addedNodes||[])if(node.nodeType===1){scan(node);changed=true;}
      if(mutation.type==="childList")for(const node of mutation.removedNodes||[])if(node.nodeType===1){for(const [video,record] of records)if(node===video||node.contains?.(video))remove(record);for(const frame of node.matches?.("iframe")?[node]:node.querySelectorAll?.("iframe")||[]){const known=frameRecords.get(frame);if(known){void send({type:"vezruEmbeddedRemoved",id:known.id,frameToken});frameRecords.delete(frame);}}changed=true;}
    }
    if(changed)schedulePlace();
  }
  function destroy() { disposed=true;clearTimeout(reportTimer);observer?.disconnect();observer=undefined;intersectionObserver?.disconnect();intersectionObserver=undefined;observedShadows=new WeakSet();lifecycle.abort();lifecycle=new AbortController();listenersOn=false;for(const record of [...records.values()])remove(record);for(const known of frameRecords.values())void send({type:"vezruEmbeddedRemoved",id:known.id,frameToken});frameRecords.clear(); }
  const api={version:VERSION,rescan,destroy,refreshPolicy};window[KEY]=api;
  chrome.runtime.onMessage.addListener((message,_sender,respond)=>{
    if(message?.type==="vezruDetectorProbe"){
      void refreshPolicy().then(async policy=>{
        if(policy?.enabled!==true){respond({ok:false,reasonCode:policy?.reason||"policy-disabled"});return;}
        if(!observer)start();
        if(message.type==="vezruDetectorProbe")await Promise.all([...records.values()].filter(record=>record.visible).map(record=>publish(record)));
        const state=statusSnapshot();void send({type:"vezruDetectorStatus",frameToken,state});
        respond({ok:true,...state});
      }).catch(()=>respond({ok:false,reasonCode:"policy-failed"}));
    }
    else if(message?.type==="vezruDisable"){blockedByPermission=true;destroy();respond({ok:true});}
    else if(message?.type==="vezruPolicyChanged"){void refreshPolicy();respond({ok:true});}
    else if(message?.type==="vezruValidateVideo"){
      const record=[...records.values()].find(value=>value.id===message.id),current=record&&classify(record.video);
      const ok=!!record&&message.frameToken===frameToken&&current.kind==="direct";
      respond(ok?{ok:true,url:current.url,title:record.title,format:current.format||"",resolution:resolution(record.video)}:{ok:false});
    }
    return true;
  });
  async function refreshPolicy(){
    const request=++policyRequest;
    try{
      const policy=await chrome.runtime.sendMessage({type:"vezruVideoPolicy"});
      if(request!==policyRequest)return;
      const wasActive=settings.enabled&&!disposed&&!blockedByPermission;
      Object.assign(settings,{enabled:policy?.enabled===true,overlay:policy?.overlay!==false,popup:policy?.popup!==false,diagnostics:policy?.diagnostics===true});
      storageReady=true;blockedByPermission=!settings.enabled;
      log("content-script-injected",{enabled:settings.enabled,reason:String(policy?.reason||"").slice(0,32)});
      if(settings.enabled){if(wasActive)schedulePlace();else start();}else if(wasActive||observer||records.size)destroy();
      return policy;
    }catch(error){
      if(request!==policyRequest)return;
      settings.enabled=false;storageReady=false;destroy();
      console.warn("[Vezru] Video detection policy is temporarily unavailable.");
      void error;
      return {enabled:false,reason:"policy-failed"};
    }
  }
  void refreshPolicy();
  log("initialized",{count:records.size});
})();
