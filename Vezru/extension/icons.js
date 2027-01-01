const paths = {
  plus:'<path d="M12 5v14M5 12h14"/>',
  close:'<path d="m5 5 14 14M19 5 5 19"/>',
  back:'<path d="m11 5-7 7 7 7M4 12h16"/>',
  download:'<path d="M12 3v15m-6-6 6 6 6-6m-13 9h14"/>',
  down:'<path d="M12 3v16m-7-7 7 7 7-7"/>',
  search:'<circle cx="10.5" cy="10.5" r="7.4"/><path d="m16 16 6 6"/>',
  sliders:'<path d="M2 5h4m5 0h11M2 12h11m5 0h4M2 19h5m5 0h10"/><circle cx="8.5" cy="5" r="2.4"/><circle cx="15.5" cy="12" r="2.4"/><circle cx="9.5" cy="19" r="2.4"/>',
  pause:'<path stroke-width="3.4" d="M8 5v14m8-14v14"/>',
  play:'<path d="M5 4.8v14.4c0 .8.8 1.2 1.4.8l12-7.2a1 1 0 0 0 0-1.6L6.4 4c-.6-.4-1.4 0-1.4.8z"/>',
  more:'<g fill="currentColor" stroke="none"><circle cx="4.5" cy="12" r="1.8"/><circle cx="12" cy="12" r="1.8"/><circle cx="19.5" cy="12" r="1.8"/></g>',
  folder:'<path d="M2 19V6c0-1 .5-1.5 1.5-1.5h5l2 2h10c1 0 1.5.5 1.5 1.5v11c0 1-.5 1.5-1.5 1.5h-17C2.5 20.5 2 20 2 19z"/>',
  launch:'<path d="M5 19 19 5M9 5h10v10"/>',
  reset:'<path d="M20 11a8 8 0 1 0 1 4M20 4v7h-7"/>',
  chevron:'<path d="m5 9 7 7 7-7"/>',
  link:'<path d="m10 14 4-4m-6 6-1 1a3.5 3.5 0 0 1-5-5l3-3a3.5 3.5 0 0 1 5 0m4 0 1-1a3.5 3.5 0 0 1 5 5l-3 3a3.5 3.5 0 0 1-5 0"/>',
  recovered:'<path d="m8 6-5 5 5 5m-5-5h12a5 5 0 0 1 0 10h-4"/>',
  video:'<path d="M4 2h11l6 6v13a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1zM15 2v6h6M10 10l5 3.5-5 3.5z"/>',
  archive:'<path d="M4 2h11l6 6v13a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1zM15 2v6h6M11 2v8m-1-7h2m-2 3h2m-2 3h2"/><circle cx="11" cy="13" r="1.35"/>',
  audio:'<path d="M2 10v4m3-6v8m3-10v12m4-16v20m4-16v12m3-10v8m3-6v4"/>',
  pdf:'<path d="M4 2h11l6 6v13a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1zM15 2v6h6M7 17c3 1 7-9 4-9-2 0 0 8 4 9 2 1 2-2 0-2-3-1-7 0-8 2z"/>',
  image:'<rect x="2" y="4" width="20" height="16" rx="1"/><circle cx="8" cy="9" r="1.2"/><path d="m2 17 5-4 3 2 5-6 7 8"/>',
  document:'<path d="M4 2h11l6 6v13a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1zM15 2v6h6m-13 4h8m-8 4h8"/>'
};
export function icon(name) {
  const node = document.createElementNS("http://www.w3.org/2000/svg","svg");
  node.setAttribute("viewBox","0 0 24 24");
  node.setAttribute("aria-hidden","true");
  node.setAttribute("fill","none");
  node.setAttribute("stroke","currentColor");
  node.setAttribute("stroke-width",["video","archive","audio","pdf","image","document"].includes(name) ? "1.2" : "1.6");
  node.setAttribute("stroke-linecap","round");
  node.setAttribute("stroke-linejoin","round");
  node.innerHTML = paths[name] || paths.document;
  return node;
}

export function mark() {
  const svg = icon("document");
  svg.setAttribute("viewBox","0 0 42 40");
  svg.setAttribute("stroke","none");
  svg.innerHTML = '<path fill="currentColor" d="M1 14h10l7 10L33 1h10L18 38Z"/><path fill="var(--mint)" d="m13 31 5 7 6-10-6 3z"/>';
  return svg;
}
