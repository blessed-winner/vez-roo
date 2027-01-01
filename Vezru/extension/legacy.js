const route=location.hash.slice(1);
const token=/^draft=([\w-]+)$/.exec(route)?.[1]||"";
const view=["transfers","library","folders","settings"].includes(route)?route:"transfers";
const port=chrome.runtime.connect({name:"vezru-legacy-manager"});
port.postMessage({view,token});
