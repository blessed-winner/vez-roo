import {mount} from "./ui.js";

function connection() {
  let port, serial = 0;
  const waiting = new Map(), listeners = new Set();
  function establish() {
    if (port) return;
    port = chrome.runtime.connect({name:"vezru-view-v1"});
    port.onMessage.addListener(message => {
      if (message.type === "reply") {
        const entry = waiting.get(message.id);
        if (!entry) return;
        waiting.delete(message.id); clearTimeout(entry.timer);
        if (message.ok) entry.resolve(message.data); else entry.reject(message.error);
      } else for (const listener of listeners) listener(message);
    });
    port.onDisconnect.addListener(() => {
      void chrome.runtime.lastError;
      port = undefined;
      for (const entry of waiting.values()) {
        clearTimeout(entry.timer); entry.reject({message:"Connection closed. Check the queue before trying the action again."});
      }
      waiting.clear();
      for (const listener of listeners) listener({type:"connection",state:"offline",message:"The extension worker disconnected."});
    });
  }
  return {
    subscribe(listener) { listeners.add(listener); establish(); },
    call(command,args) {
      establish();
      const id = String(++serial);
      return new Promise((resolve,reject) => {
        const timer = setTimeout(() => { waiting.delete(id); reject({message:"The host did not respond. Check the queue before retrying."}); },18000);
        waiting.set(id,{resolve,reject,timer});
        port.postMessage({id,command,args});
      });
    }
  };
}

const mode=document.documentElement.dataset.mode;
let initialView="transfers",initialJob="";
if(mode==="mini"){
  const saved=await chrome.storage.session.get(["miniView","miniSelected"]);
  const route=location.hash.slice(1);
  if(["transfers","library","folders","settings"].includes(route))initialView=route;
  else if(saved.miniView)initialView=saved.miniView;
  initialJob=String(saved.miniSelected||"");
}
mount(document.querySelector("#app"), {mode,bridge:connection(),initialView,initialJob});
