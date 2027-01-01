import {icon,mark} from "./icons.js";
import {active,bytes,category,eta,jobDate,linkName,numeric,progress,stateText,todayBounds} from "./model.js";

function element(tag, className, ...children) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  for (const child of children) if (child != null) node.append(child);
  return node;
}
function button(label, run, {glyph, className="link", only=false}={}) {
  const node = element("button",className,glyph && icon(glyph),!only && label || null);
  node.type="button"; node.addEventListener("click",run);
  if (only) { node.setAttribute("aria-label",label); node.title=label; }
  return node;
}
const iconButton = (label,glyph,run) => button(label,run,{glyph,className:"icon-button"+(glyph==="more"?" ellipsis":""),only:true});
const brand = popup => element("span",popup?"brand popup-brand":"brand",mark(),"Vezru");
const allowed = (job,action) => job.actions?.includes(action);
const period = new Intl.DateTimeFormat("en-US",{hour:"numeric",minute:"2-digit"});
const knownTitle = title => ["transfers","library","folders","settings"].includes(title);

function controlName(action,job) {
  if (action === "Retry" && job.bodyComplete) return "Retry saving";
  return action;
}

function fill(job, value) {
  const track = element("div","track" + (job.state==="Paused"?" paused":"") + (!value.known?" unknown":""));
  track.setAttribute("role","progressbar");
  track.setAttribute("aria-label",job.name+" download progress");
  const start = element("span","start"), end = element("span","end");
  if (value.known) {
    track.setAttribute("aria-valuenow",String(value.percent));
    track.setAttribute("aria-valuetext",`${value.percent}% \u00b7 ${bytes(value.received)} of ${bytes(value.total)}`);
    if (value.reused) { start.style.width=value.reused+"%"; track.append(start); }
    end.style.width=Math.max(0,value.fill-value.reused)+"%";
  } else {
    track.setAttribute("aria-valuetext",bytes(value.received)+" received ? total unknown");
  }
  track.append(end); return track;
}

function metadata(job, value, popup) {
  const line = element("div","meta");
  const transfer = job.state === "Transferring";
  const recovered = numeric(job.reused)>0 && transfer;
  const items = [];
  if (!popup && (transfer || job.state==="Paused")) items.push(value.total==null ? bytes(value.received)+" \u00b7 total unknown" : bytes(value.received)+" of "+bytes(value.total));
  if (popup && transfer && !value.known) items.push(bytes(value.received)+" received");
  if (popup && recovered) items.push(element("span","recovered",bytes(job.reused)+" recovered"));
  if (transfer && numeric(job.rate) && (!popup || !recovered)) items.push(bytes(job.rate)+"/s");
  if (transfer && value.known && job.etaSeconds != null) items.push(eta(job.etaSeconds));
  if (!popup && recovered) line.dataset.recovered="true";
  if (popup && job.state==="Paused") items.push("Paused", value.percent===null ? bytes(value.received) : value.percent+"%");
  if (!["Transferring","Paused"].includes(job.state)) items.push(stateText(job));
  if (job.state==="Waiting" && job.retryAt) items.push("Retry at "+period.format(new Date(job.retryAt*1000)));
  items.forEach((item,i) => { if (i) line.append(element("span","dot","\u2022")); line.append(item); });
  if (line.dataset.recovered) line.append(element("span","recovered",icon("recovered"),bytes(job.reused)+" recovered"));
  return line;
}

export function mount(root, options) {
  const {mode, bridge} = options, popup = mode==="popup", mini=true;
  const clock = options.clock || (()=>new Date());
  let online=false, info, folders=[], draftToken, dialogDraft, popupForm=false, currentDialog;
  let preferences={theme:"system",interfaceSize:"standard",preferredManager:"mini",autoMini:false,videoEnabled:true,videoOverlay:true,videoPopup:true,videoDiagnostics:false,videoExcludedSites:[]},settingsError="";
  let jobs=[], today=[], totals={history:0,today:0,transfers:0}, aggregate={}, pageCursor, statusMessage="";
  let signedDraft, view=knownTitle(options.initialView)?options.initialView:"transfers", miniSelected=String(options.initialJob||""), search="", filterKind="", filterScope="", filterDate="", filterOpen=false;
  let refreshEpoch=0, queuedRefresh=0, sequence=0n, busy=false, filterSignature,diagnosticOutput;
  const keyed = new Map();
  const notifier = document.querySelector("#announcer");
  const note = text => { if (notifier && notifier.textContent!==text) notifier.textContent=text; };
  const call = (command,args={}) => bridge.call(command,args);
  const page = element("div",popup?"popup":mini?"mini-app":"shell");
  const body = element("main",popup?"popup-main":mini?"mini-main":"manager");
  const connection = element("div","notice inline");
  const heading = element("h1",null,"Downloads");
  const listing = element("div");
  const filters = element("div","options");
  const foot = element("footer","popup-foot");
  const header = element("header",popup?"popup-head":mini?"mini-head":"toolbar");
  const picker = element("input"); picker.type="search"; picker.placeholder="Search downloads"; picker.setAttribute("aria-label","Search downloads");
  let searchTimeout;
  picker.addEventListener("input",()=>{ search=picker.value; clearTimeout(searchTimeout); searchTimeout=setTimeout(()=>void refresh(),180); });
  picker.addEventListener("keydown",event=>{ if(event.key==="Escape"){filterOpen=false;search="";picker.value="";renderTools();void refresh();miniMenuSummary.focus();} });
  const add = button("Add link",()=>showForm(),{glyph:"plus",className:"primary"});
  const miniMenu=element("details","mini-menu"),miniMenuSummary=element("summary",null,"Menu"),miniMenuItems=element("div","mini-menu-items");
  for(const [name,label] of [["transfers","Transfers"],["library","Library"],["folders","Folders"],["settings","Settings"]])miniMenuItems.append(button(label,()=>{miniMenu.open=false;setView(name);},{className:"mini-menu-item"}));
  miniMenuItems.append(button("Search downloads",()=>{miniMenu.open=false;filterOpen=true;renderTools();picker.focus();},{className:"mini-menu-item"}));
  miniMenu.append(miniMenuSummary,miniMenuItems);
  const titleRow = element("div","page-title",heading,add);
  const groups = new Map();
  const fresh = (key,label,extra) => {
    if (!groups.has(key)) {
      const count=element("span","count"), controls=element("div","section-actions"), rows=element("div");
      const title=element("h2",null,label,count);
      const section=element("section",null,element("div","section-header",title,controls),rows);
      controls.append(...(extra||[])); groups.set(key,{section,count,controls,rows});
    }
    return groups.get(key);
  };
  const rateText=element("span","rate");
  const rate=element("span","inline",icon("down"),rateText);
  const pauseAll=button("Pause all",()=>operation("pauseAll"),{glyph:"pause"});
  const openLibrary=button("View library",()=>setView("library"),{glyph:"launch"}); openLibrary.append(openLibrary.firstChild);
  const popupRate=element("span","inline",icon("down"),element("span"));
  const popupCount=element("span","count");
  const summary=element("div","popup-summary",element("h2",null,"Downloading",popupCount),popupRate);
  const popupRows=element("div");
  const videoPanel=element("section","video-panel");
  const support=element("div");
  const pager=button("Load more",()=>void refresh(true),{className:"secondary"});
  const paging=element("div","pager",pager);
  const empty=element("p","message");
  if (popup) {
    header.append(brand(true),element("div","group",iconButton("New download","plus",()=>showForm()),iconButton("Settings","sliders",()=>operation("openManager",{view:"settings"}))));
    body.append(connection,videoPanel,summary,popupRows,empty);
    foot.append(button("Open manager",()=>operation("openMini"),{glyph:"launch",className:"inline link"}));
    page.append(header,body,foot);
  } else if(mini) {
    header.append(brand(true),element("div","mini-head-actions",iconButton("New download","plus",()=>showForm()),miniMenu,iconButton("Reset manager window position","reset",()=>operation("resetMiniBounds"))));
    body.append(titleRow,connection,filters,listing,paging,support);
    page.append(header,body);
  }
  root.append(page);
  render();

  function setView(next) {
    if (!knownTitle(next)) return;
    const changed=view!==next;
    view=next;search="";picker.value="";filterOpen=false;filterKind="";filterScope="";filterDate="";
    if(mini)void globalThis.chrome?.storage?.session?.set({miniView:next});
    if(changed){ jobs=[]; today=[]; pageCursor=null;render(); void refresh(); }
  }
  function setMiniSelected(id=""){
    miniSelected=String(id||"");
    void globalThis.chrome?.storage?.session?.set({miniSelected});
    render();
  }
  function row(job, completed=false, small=false) {
    const key=(small?"small":completed?"done":"progress")+job.id;
    let state=keyed.get(key);
    if (!state) {
      const title=element("h3","trim"), percent=element("span","percent"), contents=element("div","job-main");
      const buttons=element("div","trailing");
      const line=element("div","job-line",title,percent);
      const size=element("span"), time=element("time");
      const graphic=element("span","file-icon");
      const result = completed ? element("article","job completed-row",graphic,element("div","completed-text",title,size),time,buttons)
        : element("article",small?"popup-row":"job",small?null:graphic,contents,buttons);
      state={result,title,percent,contents,buttons,line,size,time,graphic,lastAction:""};
      keyed.set(key,state);
    }
    if (state.job === job) return state.result;
    state.job=job;
    state.result.setAttribute("aria-label",job.name);
    if(state.title.title!==job.name){
      state.title.title=job.name;
      const dot=job.name.lastIndexOf(".");
      if(dot>0&&job.name.length-dot<=12){
        state.title.classList.add("file-label");
        state.title.replaceChildren(element("span","trim",job.name.slice(0,dot)),element("span","file-extension",job.name.slice(dot)));
      }else{
        state.title.classList.remove("file-label");
        state.title.textContent=job.name;
      }
    }
    if(state.graphic.dataset.icon!==job.kind){ state.graphic.dataset.icon=job.kind;state.graphic.replaceChildren(icon(job.kind)); }
    const value=progress(job);
    if(completed){
      state.time.textContent=jobDate(job).getTime()>0 ? period.format(jobDate(job)) : "";
      state.size.textContent=bytes(numeric(job.total)||value.received);
    } else {
      state.result.classList.toggle("paused-row",job.state==="Paused");
      state.result.classList.toggle("compact",small&&!active(job));
      state.percent.textContent=(small&&job.state==="Paused")||value.percent===null?"":value.percent+"%";
      state.contents.replaceChildren(state.line,...(small&&!active(job)?[]:[fill(job,value)]),metadata(job,value,small));
    }
    const control=completed?"Reveal":allowed(job,"Pause")&&active(job)?"Pause":allowed(job,"Resume")&&job.state==="Paused"?"Resume":
      allowed(job,"Start")?"Start":allowed(job,"Retry")&&job.state==="Attention"?"Retry":"";
    if(control!==state.lastAction || !state.buttons.childElementCount) {
      state.lastAction=control;
      state.buttons.replaceChildren();
      if(control) state.buttons.append(iconButton(control==="Reveal"?"Show in folder":control,control==="Reveal"?"folder":control==="Pause"?"pause":"play",()=>control==="Reveal"?
        operation("reveal",{job:String(state.job.id)}):act(state.job,control)));
      if(!small) state.buttons.append(iconButton("More actions for "+job.name,"more",()=>details(state.job)));
      if(mini)state.buttons.append(button("Details",()=>setMiniSelected(state.job.id),{className:"mini-detail-link"}));
    }
    return state.result;
  }
  function arrange(parent,nodes) {
    const keep=new Set(nodes);
    for(const child of [...parent.children]) if(!keep.has(child)) child.remove();
    nodes.forEach((node,index)=>{if(parent.children[index]!==node)parent.insertBefore(node,parent.children[index]||null);});
  }
  function results(group, data, messageCount=data.length, completed=false) {
    group.count.textContent=String(messageCount);
    arrange(group.rows,data.map(job=>row(job,completed)));
    return group.section;
  }
  function renderConnection() {
    connection.hidden=online && !statusMessage;
    connection.replaceChildren();
    if(connection.hidden) return;
    connection.append(element("span",null,statusMessage||"Connecting to the Windows host\u2026"));
    if(!online) connection.append(button("Reconnect",()=>operation("reconnect")));
  }
  function renderTools() {
    if(popup) return;
    filters.hidden=!(filterOpen||view==="library");
    const signature=JSON.stringify([view,filterOpen,filterScope,filterKind,filterDate,folders.map(folder=>folder.name)]);
    if(signature===filterSignature)return;
    filterSignature=signature;
    const filterSelect=(label,values,value,update)=>{
      const select=element("select");select.setAttribute("aria-label",label);
      for(const [key,name] of values) { const opt=element("option",null,name);opt.value=key;select.append(opt); }
      select.value=value; select.onchange=()=>{update(select.value);void refresh();}; return select;
    };
    filters.replaceChildren();
    if(filterOpen||view==="library")filters.append(picker);
    if(view==="library") {
      filters.append(filterSelect("Status",[["complete","Completed"],["all","All statuses"],["attention","Needs attention"],["paused","Paused"]],filterScope||"complete",v=>{filterScope=v;}),
        filterSelect("File type",[["","All file types"],...folders.map(folder=>[folder.name,folder.name])],filterKind,v=>filterKind=v),
        filterSelect("Date",[["","All dates"],["today","Today"]],filterDate,v=>filterDate=v),
        button("Clear completed history",()=>confirmAction("Clear completed history","Completed files will stay in their folders.",()=>operation("clearHistory"))));
    }
  }
  function render() {
    renderConnection();
    if (popup && !popupForm) {
      const inFlight=jobs.filter(active), paused=jobs.filter(job=>job.state==="Paused");
      popupCount.textContent=String(aggregate.active??inFlight.length);
      popupRate.lastChild.textContent=numeric(aggregate.rate)?bytes(aggregate.rate)+"/s":"";
      popupRate.hidden=!numeric(aggregate.rate);
      arrange(popupRows,[...inFlight,...paused,...jobs.filter(job=>job.state==="Deferred"),...(!inFlight.length&&!paused.length ? today.slice(0,1):[])].map(job=>row(job,job.state==="Complete",true)));
      empty.textContent=online&&!popupRows.children.length?"No downloads in progress.":""; empty.hidden=!empty.textContent;
      return;
    }
    if(popup) return;
    const title={transfers:"Downloads",library:"Library",folders:"Folders",settings:"Settings"};
    heading.textContent=mini&&view==="transfers"&&miniSelected?"Transfer":title[view];add.hidden=mini||view!=="transfers"&&view!=="library";
    renderTools();
    listing.hidden=!["transfers","library"].includes(view);
    paging.hidden=pageCursor==null||listing.hidden;
    support.hidden=!listing.hidden;
    if(view==="transfers") {
      if(mini&&miniSelected){
        const selected=jobs.find(job=>String(job.id)===miniSelected);
        if(selected){const back=button("Back to Transfers",()=>setMiniSelected(""),{className:"link mini-back"});listing.replaceChildren(back,row(selected,selected.state==="Complete"));return;}
        miniSelected="";void globalThis.chrome?.storage?.session?.set({miniSelected:""});
      }
      const list=[];
      const inFlight=jobs.filter(active),paused=jobs.filter(job=>job.state==="Paused");
      rateText.textContent=numeric(aggregate.rate)?bytes(aggregate.rate)+"/s":"";
      rate.hidden=!numeric(aggregate.rate);
      const div=element("span","divider"); div.hidden=rate.hidden;
      if(inFlight.length) list.push(results(fresh("active","In progress",[rate,div,pauseAll]),inFlight,search?inFlight.length:(aggregate.active??inFlight.length)));
      if(paused.length) list.push(results(fresh("paused","Paused"),paused,aggregate.paused??paused.length));
      const remaining=jobs.filter(job=>!active(job)&&job.state!=="Paused"&&job.state!=="Complete");
      const waiting=remaining.filter(job=>["Deferred","Queued","Waiting"].includes(job.state));
      const attention=remaining.filter(job=>!waiting.includes(job));
      if(attention.length) list.push(results(fresh("attention","Needs attention"),attention,aggregate.attention??attention.length));
      if(waiting.length) list.push(results(fresh("waiting","Queued"),waiting,aggregate.queued??waiting.length));
      if(today.length) list.push(results(fresh("today","Completed today",[openLibrary]),today,totals.today,true));
      if(!list.length&&online) { empty.textContent="No downloads yet. Use Add link to start.";empty.hidden=false;list.push(empty); }
      arrange(listing,list);
    } else if (view==="library") {
      const list=fresh("library","Downloads");
      arrange(list.rows,jobs.map(job=>row(job,job.state==="Complete")));
      list.count.textContent=String(totals.history);
      if (!jobs.length && online) { empty.textContent="No matches.";empty.hidden=false; }
      arrange(listing,jobs.length?[list.section]:online?[empty]:[]);
    } else if (view==="folders") {
      renderFolders();
    } else {
      renderSettings();
    }
  }
  async function savePreference(key,value,focusKey=key){
    const previous=preferences[key];settingsError="";preferences={...preferences,[key]:value};renderSettings();
    try{preferences=await call("setPreference",{key,value});settingsError="";renderSettings();support.querySelector(`[data-setting="${focusKey}"]`)?.focus();}
    catch(error){preferences={...preferences,[key]:previous};settingsError=error?.message||"That setting could not be saved. Try again.";renderSettings();support.querySelector(`[data-setting="${focusKey}"]`)?.focus();note(settingsError);}
  }
  function settingSwitch(label,key,disabled=false){
    const control=element("button","switch-control");control.type="button";control.setAttribute("role","switch");control.setAttribute("aria-label",label);control.setAttribute("aria-checked",String(preferences[key]===true));control.disabled=disabled;control.dataset.setting=key;
    control.append(element("span","switch-thumb"));control.addEventListener("click",()=>void savePreference(key,!preferences[key]));return control;
  }
  function segmented(label,key,choices){
    const group=element("div","segmented");group.setAttribute("role","radiogroup");group.setAttribute("aria-label",label);
    for(const [value,text] of choices){const item=element("label","segment"),input=element("input");input.type="radio";input.name="setting-"+key;input.value=value;input.checked=preferences[key]===value;input.dataset.setting=key;input.setAttribute("aria-label",text);input.addEventListener("change",()=>void savePreference(key,value,key));item.append(input,element("span",null,text));group.append(item);}
    return group;
  }
  function settingsRow(title,description,control){
    const copy=element("div","setting-copy",element("strong",null,title));if(description)copy.append(element("span","setting-help",description));return element("div","setting-row",copy,element("div","setting-control",control));
  }
  function settingsGroup(title,rows){return element("section","settings-group",element("h2",null,title),...rows);}
  function renderSettings(){
    support.className="settings-content";
    const diagnostics=element("details","connection-disclosure");
    const connectionState=element("span","connection-state",online?"Connected":"Disconnected");connectionState.dataset.state=online?"online":"offline";
    const summary=element("summary",null,"Connection & diagnostics ",connectionState);
    const connectionRows=[settingsRow("Windows host",info?.engineVersion?`Engine ${info.engineVersion}`:"Queue access and transfers",element("div","setting-actions",!online?button("Reconnect",()=>operation("reconnect"),{className:"secondary"}):element("span","status-quiet",info?.engineVersion?"Ready":"Connected"))),
      settingsRow("Extension",`Version ${globalThis.chrome?.runtime?.getManifest?.().version||"0.4.1"}`,element("span","status-quiet","Chrome extension")),
      settingsRow("Video diagnostics","Show sanitized detector events in the DevTools console.",settingSwitch("Enable video diagnostics","videoDiagnostics")),
      element("p","settings-note","Closing this view keeps transfers running. Fully exiting Chrome can interrupt them until the host reconnects.")];
    diagnostics.append(summary,...connectionRows);
    diagnosticOutput=undefined;
    if(preferences.videoDiagnostics){
      diagnosticOutput=element("pre","diagnostic-output","Waiting for a permitted page report.");
      const copyDiagnostic=button("Copy diagnostic",async()=>{try{const value=await call("getVideoDiagnostics");if(!value.record)throw Error("No page report is available yet.");await navigator.clipboard.writeText(JSON.stringify(value.record,null,2));note("Sanitized video diagnostic copied.");}catch(error){note(error?.message||"Could not copy the diagnostic.");}},{className:"secondary"});
      diagnostics.append(element("div","diagnostic-tools",diagnosticOutput,copyDiagnostic));
      void call("getVideoDiagnostics").then(value=>{if(diagnosticOutput?.isConnected&&value.record)diagnosticOutput.textContent=JSON.stringify(value.record,null,2);}).catch(()=>{});
    }
    const excluded=button(`Manage (${preferences.videoExcludedSites.length})`,()=>openExcludedSites(),{className:"secondary"});
    const groups=[
      settingsGroup("Appearance",[
        settingsRow("Theme","",segmented("Theme","theme",[["system","System"],["light","Light"],["dark","Dark"]])),
        settingsRow("Interface size","",segmented("Interface size","interfaceSize",[["compact","Compact"],["standard","Standard"],["large","Large"]]))
      ]),
      settingsGroup("Downloads",[
        settingsRow("Show manager when a download starts","",settingSwitch("Show manager when a download starts","autoMini")),
        settingsRow("Save data","On uses one stream and preserves progress. Off allows validated range acceleration.",settingSwitch("Save data","saveData")),
        settingsRow("Download folders","",button("Manage folders ›",()=>setView("folders"),{className:"link"}))
      ]),
      settingsGroup("Video detection",[
        settingsRow("Detect videos automatically","On sites where Chrome allows access.",settingSwitch("Detect videos automatically","videoEnabled")),
        settingsRow("Show download button on videos","",settingSwitch("Show download button on videos","videoOverlay",!preferences.videoEnabled)),
        settingsRow("List videos in popup","",settingSwitch("List videos in popup","videoPopup",!preferences.videoEnabled)),
        settingsRow("Excluded sites","Exact hostnames where automatic detection is paused.",excluded)
      ]),
      diagnostics
    ];
    if(settingsError)groups.push(element("p","settings-error",settingsError));
    support.replaceChildren(...groups);
    if(statusMessage){const error=element("p","settings-error",statusMessage);support.append(error);}
  }
  function openExcludedSites(){
    const content=element("div","excluded-manager"),field=element("input","site-entry"),addSite=button("Add site",async()=>{try{preferences=await call("manageExcludedSites",{hostname:field.value});field.value="";draw();}catch(error){message.textContent=error?.message||"Could not save that hostname.";}},{className:"secondary"}),message=element("p","message");
    field.type="text";field.placeholder="example.com or https://example.com/path";field.setAttribute("aria-label","Website hostname");
    const list=element("div","excluded-list");
    function draw(){list.replaceChildren(...preferences.videoExcludedSites.map(site=>element("div","excluded-item",element("span",null,site),button("Remove",async()=>{try{preferences=await call("manageExcludedSites",{remove:site});draw();}catch(error){message.textContent=error?.message||"Could not remove that site.";}},{className:"link"}))));}
    draw();content.append(element("div","excluded-add",field,addSite),message,list);dialog("Excluded sites",content);field.focus();
  }
  function renderFolders(){
    support.className="folders-content";
    const rows=folders.filter(folder=>Number.isSafeInteger(folder.id)&&folder.id>=1&&folder.id<=23).map(folder=>{
      const path=String(folder.path||folder.label||"Not available"),unavailable=folder.available===false,offline=!online;
      const pieces=path.split(/[\\/]/).filter(Boolean),shortPath=pieces.length>4?`${pieces.slice(0,2).join("\\")}\\…\\${pieces.slice(-2).join("\\")}`:path;
      const open=button("Open",()=>void operation("openFolder",{id:folder.id}),{className:"link"});open.setAttribute("aria-label",`Open ${folder.name} folder`);open.disabled=offline||unavailable;
      const menu=element("details","folder-actions"),summary=element("summary",null,"Actions");summary.setAttribute("aria-label",`${folder.name} folder actions`);
      const copy=button("Copy path",async()=>{try{await navigator.clipboard.writeText(path);note(folder.name+" path copied.");}catch{note("Clipboard is unavailable. Select the folder path to copy it.");}},{className:"menu-action"});
      const change=button("Change folder…",()=>void changeFolder(folder),{className:"menu-action"});change.disabled=!online;
      menu.append(summary,element("div","folder-menu",copy,change));
      if(folder.id<=7){const reset=button("Reset to default",()=>void resetFolder(folder),{className:"menu-action"});reset.disabled=!online;menu.querySelector(".folder-menu").append(reset);}
      const pathView=element("span","folder-path",shortPath+(unavailable?" · unavailable":""));pathView.title=path;pathView.setAttribute("aria-label",path);
      const line=element("div","folder-row",element("span","folder-icon",icon("folder")),element("strong","folder-name",folder.name),pathView,open,menu);line.title=path;line.setAttribute("aria-label",`${folder.name}: ${path}${unavailable?", unavailable":""}`);
      return line;
    });
    support.replaceChildren(element("div","folder-list",...rows),button("Add approved folder",()=>void chooseFolder(),{className:"secondary"}),element("p","settings-note","Choose an existing approved destination or add a folder with the Windows picker. Changes apply to future downloads; queued and saved files stay where they are."));
    if(!online)support.prepend(element("p","folder-offline","Windows host disconnected. Paths remain visible; Open, Change and Reset are available after reconnecting."));
    if(statusMessage)support.append(element("p","settings-error",statusMessage));
  }
  async function changeFolder(folder){
    const approved=await chooseFolder();if(!approved)return;
    try{const connected=await operation("reconnect");if(!connected)throw Error("The Windows host is disconnected. The old folder mapping is unchanged.");await call("setFolder",{category:folder.name,id:approved.id});statusMessage="Folder updated for future downloads. Reconnect to refresh the folder list.";renderFolders();}
    catch(error){statusMessage=error?.message||"Could not update this folder. The previous destination is still active.";renderFolders();}
  }
  async function resetFolder(folder){
    try{await call("resetFolder",{category:folder.name});statusMessage="Default folder restored for future downloads. Reconnect to refresh the folder list.";renderFolders();}
    catch(error){statusMessage=error?.message||"Could not reset this folder. The previous destination is still active.";renderFolders();}
  }
  async function refreshVideos(){
    if(!popup)return;
    try{
      const state=await call("videoCandidates");if(!state.show){videoPanel.replaceChildren();return;}
      const detected=[...new Map(state.items.map(item=>[item.id,item])).values()];
      const heading=element("h2",null,"Videos on this page");
      let status="";
      if(state.detectionDisabled)status="Video detection is turned off in Settings.";
      else if(state.excluded)status="Detection is paused for this site. Turn it on to detect videos automatically.";
      else if(state.permissionRequired)status="Chrome is not allowing access to this site. In Chrome site controls, allow Vezru and refresh this page.";
      else if(!state.enabled||!state.detectorReady){
        if(state.detectorReason==="starting")status="Checking for videos…";
        else status="Couldn’t connect to this page.";
      }
      const siteEnabled=!state.detectionDisabled&&!state.excluded;
      const siteSwitch=element("button","switch-control site-detection");siteSwitch.type="button";siteSwitch.setAttribute("role","switch");siteSwitch.setAttribute("aria-label","Detect on this site");siteSwitch.setAttribute("aria-checked",String(siteEnabled));siteSwitch.disabled=state.detectionDisabled;siteSwitch.append(element("span","switch-thumb"));siteSwitch.addEventListener("click",async()=>{siteSwitch.disabled=true;try{await call("excludeSite",{hostname:state.site,excluded:!state.excluded});await refreshVideos();}catch(error){note(error?.message||"Could not change this site setting.");siteSwitch.disabled=state.detectionDisabled;}});
      const siteLine=element("div","popup-site-line",element("span","site-host",state.site),element("span",null,"Detect on this site"),siteSwitch);
      const rows=detected.map(candidate=>{
        const meta=[candidate.format,candidate.resolution].filter(Boolean).join(" · ");
        const info=element("span","video-info",candidate.classification==="direct"?meta||"Direct video":"" );
        const row=element("div","video-candidate-row",element("div",null,element("strong",null,candidate.label),info));
        if(candidate.downloadable)row.append(button("Download",()=>{void operation("selectVideo",{id:candidate.id});},{className:"secondary"}));
        else {const text=candidate.downloadable?"Reconnect to Windows host to download":candidate.classification==="pending"?"Waiting for source":candidate.classification==="streaming"?`${candidate.format||"Streaming"} · not supported yet`:candidate.classification==="blob"?"Browser media stream · not supported":candidate.classification==="embedded"?(candidate.permissionGranted?"Permission granted · waiting for player detection":"Embedded player · site permission required"):candidate.reason||"Unavailable";row.querySelector("div").append(element("span","video-info",text));}
        return row;
      });
      videoPanel.replaceChildren(heading,siteLine,...(status?[element("p","message",status)]:[]),...rows);
    }catch(error){videoPanel.replaceChildren(element("p","message",error?.message||"Could not read video status for this tab." ));}
  }
  async function refresh(append=false) {
    if(!online||(!popup&&["folders","settings"].includes(view))) return;
    const epoch=++refreshEpoch;
    try {
      const library=view==="library"&&!popup;
      const requested={scope:library?(filterScope==="all"?"":filterScope||"complete"):"transfers",search,kind:library?filterKind:"",cursor:append?pageCursor:null,
        ...(library&&filterDate==="today"?todayBounds(clock()):{})};
      const data=await call("list",requested);
      if(epoch!==refreshEpoch) return;
      const reading=BigInt(data.sequence||0);
      if(reading<sequence && !append) { scheduleRefresh(); return; }
      sequence=reading>sequence?reading:sequence;
      if(append){const unique=new Map(jobs.map(job=>[job.id,job]));for(const job of data.jobs)unique.set(job.id,job);jobs=[...unique.values()];}
      else jobs=data.jobs;
      if(!library&&data.activeJobs?.length){
        const visible=new Map(jobs.map(job=>[job.id,job]));
        for(const job of data.activeJobs)visible.set(job.id,job);
        jobs=[...visible.values()];
      }
      pageCursor=data.cursor;
      aggregate=data.aggregate||{};
      totals[library?"history":"transfers"]=data.total;
      if(!library){
        const completed=await call("list",{scope:"complete",search,...todayBounds(clock())});
        if(epoch!==refreshEpoch) return;
        today=[...completed.jobs].sort((a,b)=>jobDate(b)-jobDate(a));totals.today=completed.total;
      }
      render();
    }catch(error){ statusMessage=error.message;renderConnection(); }
  }
  function scheduleRefresh() {
    clearTimeout(queuedRefresh);queuedRefresh=setTimeout(()=>void refresh(),150);
  }
  function event(message) {
    if(message.type==="miniNavigate"&&mini){miniSelected=String(message.job||"");if(message.view&&knownTitle(message.view))setView(message.view);else render();if(message.token)void call("draft",{token:String(message.token)}).then(draft=>{if(draft?.url)showForm(draft.url,draft.filename||"",draft);}).catch(()=>note("This saved download link expired. Add the link again."));return;}
    if(message.type==="miniSelect"&&mini){setMiniSelected(message.job||"");return;}
    if(message.type==="connection"){
      const next=message.state==="online",changed=next!==online;
      online=next;
      if(!online){statusMessage=message.message||"Windows host disconnected.";jobs=[];today=[];aggregate={};sequence=0n;}
      else {statusMessage="";info=message.data;folders=info.folders||folders;void globalThis.chrome?.storage?.local?.set({approvedFolders:folders}).catch(()=>{});if(changed)void refresh();}
      if(popup)void refreshVideos();
      render();
      return;
    }
    if(message.type==="preferencesChanged"){
      void call("getPreferences").then(value=>{preferences=value;if(view==="settings")renderSettings();}).catch(()=>{});
      return;
    }
    if(message.type==="videoDiagnosticUpdated"){if(diagnosticOutput?.isConnected)void call("getVideoDiagnostics").then(value=>{if(diagnosticOutput?.isConnected&&value.record)diagnosticOutput.textContent=JSON.stringify(value.record,null,2);}).catch(()=>{});return;}
    if(message.type==="draftReady"){void readDraft();return;}
    if(message.type==="videoCandidate"){if(popup)void refreshVideos();return;}
    if(message.type==="resync"){void refresh();return;}
    if(message.type!=="event"||!online)return;
    const next=BigInt(message.sequence);
    if(next<=sequence)return;
    if(next!==sequence+1n){scheduleRefresh();return;}
    sequence=next;
    const id=String(message.jobId);
    const index=jobs.findIndex(job=>String(job.id)===id);
    const before=jobs[index],job=message.job;
    if(before&&job&&before.state===job.state&&["Transferring","Checking","Publishing"].includes(job.state)){
      if(BigInt(job.generation)<BigInt(before.generation)) return;
      jobs[index]=job;
      aggregate.rate=jobs.filter(active).reduce((sum,item)=>sum+numeric(item.rate),0);
      render(); return;
    }
    if(!job&&index>=0)jobs.splice(index,1);
    if(job) note(job.name+" ? "+stateText(job));
    scheduleRefresh();
  }
  bridge.subscribe(event);
  void globalThis.chrome?.storage?.local?.get("approvedFolders").then(saved=>{if(!folders.length&&Array.isArray(saved.approvedFolders)){folders=saved.approvedFolders;if(view==="folders")renderFolders();}}).catch(()=>{});
  void call("getPreferences").then(async value=>{
    preferences=value;
    if(value.legacyPreferredManagerPending){const old=localStorage.getItem("vezru-preferred-manager"),chosen=["mini","full"].includes(old)?old:"mini";preferences=await call("setPreference",{key:"preferredManager",value:chosen});}
    if(view==="settings")renderSettings();
  }).catch(error=>{settingsError=error?.message||"Settings could not be loaded.";});
  if(popup)void refreshVideos();
  async function operation(command,args={}) {
    try {
      const result=await call(command,args);
      if(command==="pauseAll") note(`${result.accepted} pause requests accepted. ${result.rejected} unavailable.`);
      if(["pauseAll","act","replaceLink","clearHistory"].includes(command)) void refresh();
      return result;
    }catch(error){statusMessage=error.message;renderConnection();note(error.message);return undefined;}
  }
  async function chooseFolder(select) {
    try {
      const result=await call("addFolder");
      if(result?.cancelled)return false;
      if(!result?.added||!Number.isSafeInteger(result.id)||typeof result.label!=="string")throw Error("The folder was not approved.");
      if(select){let option=[...select.options].find(item=>item.value===String(result.id));if(!option){option=element("option",null,result.label);option.value=String(result.id);option.dataset.name="Custom";select.append(option);}select.value=String(result.id);}
      statusMessage="Folder approved. Reconnecting to load the new destination.";renderConnection();
      return result;
    }catch(error){statusMessage=error.message||"Could not approve that folder.";renderConnection();note(statusMessage);return false;}
  }
  function act(job,action) {
    const send=()=>operation("act",{job:String(job.id),generation:String(job.generation||"0"),action});
    if(action==="Restart"||action==="Discard"){
      const verb=action==="Restart"?"Restart download":"Discard incomplete download";
      confirmAction(verb,`${bytes(job.durable||job.received)} of saved data will be released.`,send);
    } else send();
  }
  function dialog(title, contents) {
    if(currentDialog)currentDialog.close();
    const previous=document.activeElement;
    const box=element("dialog");
    const h=element("h2",null,title); h.id="vezru-dialog-title";box.setAttribute("aria-labelledby",h.id);
    box.append(element("div","dialog-head",h,iconButton("Close","close",()=>box.close())),contents);
    box.addEventListener("close",()=>{box.remove();if(currentDialog===box)currentDialog=undefined;if(previous?.isConnected)previous.focus();});
    root.append(box);currentDialog=box;box.showModal();return box;
  }
  function confirmAction(title,copy,run) {
    const contents=element("div",null,element("p",null,copy));
    const box=dialog(title,contents);
    contents.append(element("div","dialog-actions",button("Cancel",()=>box.close(),{className:"secondary"}),
      button(title,async()=>{box.close();await run();},{className:"primary"})));
    box.querySelector(".secondary")?.focus();
  }
  function details(job) {
    const grid=element("dl","detail-grid");
    const contents=element("div",null,grid);
    const box=dialog(job.name,contents);
    function values(current){
      grid.replaceChildren();
      for(const [key,value] of [["State",stateText(current)],["Destination",current.destination],["Origin",current.origin],["Received",bytes(current.received)],
          ["Durable",bytes(current.durable)],["Recovered",bytes(current.reused)],...(numeric(current.duplicateBytes)>0?[["Duplicate payload discarded",bytes(current.duplicateBytes)]]:[]),["Retries",String(current.retries??0)],["Integrity",current.integrity==="ChecksumMatched"?"Checksum matched":current.integrity||"Pending"],["SHA-256",current.sha256],["Reason",current.reason]]){
        if(value)grid.append(element("dt",null,key),element("dd",null,value));
      }
      contents.querySelector(".dialog-actions")?.remove();
      const actions=element("div","dialog-actions");
      for(const action of current.actions||[])actions.append(button(controlName(action,current),()=>{box.close();act(current,action);},{className:"secondary"}));
      if(current.state==="Complete")actions.append(button("Show in folder",()=>{box.close();void operation("reveal",{job:String(current.id)});},{className:"secondary"}));
      if(current.canReplaceLink)actions.append(button("Replace link",()=>{box.close();replaceLink(current);},{className:"secondary"}));
      contents.append(actions);
    }
    values(job);
    call("details",{job:String(job.id)}).then(current=>{if(box.open) values(current);}).catch(error=>{if(box.open)contents.append(element("p","message",error.message));});
  }
  function replaceLink(job) {
    const input=element("input");input.type="url";input.required=true;input.setAttribute("aria-label","Replacement download link");
    const form=element("form",null,element("label",null,"Download link",input));
    const error=element("p","message");form.append(error);
    const submit=element("button","primary","Save replacement");submit.type="submit";
    form.append(element("div","dialog-actions",submit));
    const box=dialog("Replace link",form);
    form.onsubmit=async event=>{event.preventDefault();try{await call("replaceLink",{job:String(job.id),generation:String(job.generation),url:input.value.trim()});box.close();void refresh();}catch(e){error.textContent=e.message;}};
  }
  function showForm(initial="",suggestedFilename="",media={}) {
    if(popupForm&&popup)return;
    const saved=options.newDownload;
    const form=element("form"), fields=element("div","form-fields");
    const realUrl=element("input");realUrl.type="url";realUrl.required=true;realUrl.autocomplete="off";realUrl.spellcheck=false;realUrl.value=saved?.link||initial;
    const filename=element("input");filename.required=true;filename.maxLength=180;filename.value=saved?.filename||suggestedFilename||linkName(realUrl.value);
    const size=element("span","muted",saved?.size != null ? bytes(saved.size) : initial ? "Unknown size" : "");
    const mediaHint=element("span","muted",[media.format,media.resolution].filter(Boolean).join(" · "));
    const select=element("select");select.required=true;
    const choices=folders.length?folders:options.folders||[];
    const refFolder=saved?.folder?.join(" / ");
    for(const folder of choices){
      const opt=element("option",null,folder.label||folder.name);opt.value=String(folder.id);opt.dataset.name=folder.name;opt.disabled=folder.available===false;select.append(opt);
    }
    function autoFolder(){ const detected=category(filename.value),preferred=media.isVideo&&detected==="Other"?"Videos":detected;const item=[...select.options].find(option=>!option.disabled&&(option.dataset.name===preferred||option.textContent===refFolder));if(item)select.value=item.value; }
    autoFolder();
    const label=(title,...controls)=>{
      const lbl=element("label",null,element("span","field-label",title),element("span","field",...controls));
      return lbl;
    };
    fields.append(label("Download link",icon("link"),realUrl),label("File name",filename,size,mediaHint),label("Save to",icon("folder"),select,icon("chevron")));
    const addFolder=button("Choose another folder…",async()=>{if(await chooseFolder(select))userFolder=true;},{className:"link"});
    const error=element("p","form-error message");error.setAttribute("role","status");
    const footer=element("div","form-actions");
    const queue=button("Add to queue",()=>void submit(true),{className:"secondary"});
    const start=button("Start download",()=>void submit(false),{className:"primary",glyph:"download"});
    footer.append(queue,start);form.append(fields,addFolder,error,footer);
    let revision=0,userName=!!suggestedFilename,userFolder=false,timer,receiptKey="",receiptToken="",closed=false;
    function validate(lookup=true){
      const url=realUrl.value.trim(),name=linkName(url),verified=++revision;
      realUrl.setCustomValidity(!url||name?"":"Enter a direct HTTP or HTTPS link.");
      if(!userName&&name)filename.value=name;
      if(!saved && name)size.textContent="Unknown size";
      if(!userFolder)autoFolder();
      clearTimeout(timer);
      if(name&&lookup&&online)timer=setTimeout(async()=>{
        try{
          const data=await call("preview",{url});
          if(closed||verified!==revision)return;
          if(!userName&&data.name)filename.value=data.name;
          if(!userFolder)autoFolder();
          size.textContent=data.size==null?"Unknown size":bytes(data.size);
          error.textContent="";
        }catch(e){ if(!closed&&verified===revision)error.textContent=e.message; }
      },250);
    }
    realUrl.oninput=()=>validate();realUrl.onblur=()=>{if(!closed)validate();};filename.oninput=()=>{userName=true;if(!userFolder)autoFolder();};select.onchange=()=>userFolder=true;
    const previous=document.activeElement;
    let box;
    const exit=()=>{
      if(closed)return;closed=true;clearTimeout(timer);
      if(popup){popupForm=false;page.dataset.view="";page.replaceChildren(header,body,foot);render();if(previous?.isConnected)previous.focus();}
      else box?.close();
    };
    if(popup){
      popupForm=true;page.dataset.view="new";
      const head=element("header","popup-head",iconButton("Back","back",exit),element("h1",null,"New download"),iconButton("Close","close",exit));
      page.replaceChildren(head,form);
      form.onkeydown=event=>{if(event.key==="Escape"){event.preventDefault();exit();}};
      head.onkeydown=form.onkeydown;
    }else{
      box=dialog("New download",form);box.addEventListener("close",()=>{closed=true;clearTimeout(timer);dialogDraft=null;});
    }
    dialogDraft=form;
    if(!saved) realUrl.focus();
    if(initial&&!saved)validate();
    async function submit(deferred) {
      if(busy)return;
      validate(false);
      if(!form.reportValidity())return;
      if(!online){error.textContent="Reconnect to the Windows host to submit this link.";return;}
      const args={url:realUrl.value.trim(),filename:filename.value,destination:Number(select.value),deferred};
      const key=JSON.stringify(args);
      if(key!==receiptKey){receiptKey=key;receiptToken=crypto.randomUUID().replaceAll("-","");}
      queue.disabled=start.disabled=busy=true;
      try{await call("submit",{...args,token:receiptToken});note(deferred?"Download queued.":"Download submitted.");exit();void refresh();}
      catch(e){if(!closed)error.textContent=e.message;}
      finally{queue.disabled=start.disabled=busy=false;}
    }
    form.onsubmit=event=>{event.preventDefault();void submit(false);};
  }
  async function readDraft() {
    const match=/^#draft=([\w-]+)$/.exec(location.hash);
    if(!popup&&!match)return;
  if(match&&match[1]===draftToken)return;
    if(match)draftToken=match[1];
    try{
      const text=await call("draft",match?{token:match[1]}:{});
      if(match)history.replaceState(null,"",location.pathname+location.search);
      if(text?.url&&!dialogDraft?.isConnected)showForm(text.url,text.filename||"",text);
      else if(match)note("This saved download link expired. Add the link again.");
    }catch{note("Could not open the saved download link. Reconnect and try again.");}
  }
  function route(){if(!popup&&location.hash==="#settings")setView("settings");else void readDraft();}
  addEventListener("hashchange",route);
  if(!options.visual)route();
  if(popup)void refreshVideos();
  if(options.newDownload)showForm(options.newDownload.link);
}
