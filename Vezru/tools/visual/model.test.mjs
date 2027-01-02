import test from "node:test";
import assert from "node:assert/strict";
import {category,progress,linkName,numeric,active,stateText,todayBounds} from "../../extension/model.js";

test("model classifies categories and clamps transfer progress",()=>{
  assert.equal(category("movie.MP4"),"Videos");
  assert.equal(category("unknown.blob"),"Other");
  assert.equal(progress({total:10,received:15,state:"Transferring"}).percent,100);
  assert.equal(progress({total:null,received:3,state:"Transferring"}).percent,null);
  assert.equal(progress({total:0,received:0,state:"Complete"}).percent,100);
});

test("model sanitizes link names and rejects credentialed URLs",()=>{
  assert.equal(linkName("https://example.invalid/path/file%3Fname.mp4?token=private"),"filename.mp4");
  assert.equal(linkName("https://user:pass@example.invalid/file.mp4"),"");
  assert.equal(linkName("file:///private/file.bin"),"");
  assert.equal(linkName("https://example.invalid/CON.txt"),"download.bin");
});

test("model handles numeric state and calendar bounds",()=>{
  assert.equal(numeric(-3),0);
  assert.equal(active({state:"Publishing"}),true);
  assert.equal(active({state:"Paused"}),false);
  assert.equal(stateText({state:"Checking"}),"Verifying");
  const bounds=todayBounds(new Date(2027,0,2,12));
  assert.equal(bounds.until-bounds.from,86400);
});
