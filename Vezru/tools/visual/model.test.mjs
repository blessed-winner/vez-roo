import test from "node:test";
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import {bytes, category, eta, linkName, progress} from "../../extension/model.js";

const fixture = JSON.parse(await readFile(new URL("fixtures/reference-state.json",import.meta.url),"utf8"));

test("the approved recovered bar uses cumulative received bytes exactly once",()=>{
  const model=progress(fixture.jobs[0]);
  assert.equal(model.fill,68);
  assert.equal(model.reused,25);
  assert.equal(model.fill-model.reused,43);
  assert.equal(bytes(model.received),"1.36 GB");
  assert.equal(eta(fixture.jobs[0].etaSeconds),"1m 18s left");
});

test("unknown totals, empty files and paused bars are distinct",()=>{
  assert.equal(progress({received:20,total:null}).percent,null);
  assert.equal(progress({received:0,total:0,state:"Complete"}).percent,100);
  assert.equal(progress({received:50,total:100,reused:25,state:"Paused"}).reused,0);
});

test("direct links suggest a safe leaf and sensible category",()=>{
  assert.equal(linkName(fixture.newDownload.link),fixture.newDownload.filename);
  assert.equal(category(fixture.newDownload.filename),"Archives");
  assert.equal(linkName("https://invalid.example/a%5Cb.zip"),"b.zip");
  assert.equal(linkName("https://invalid.example/CON.pdf"),"download.bin");
  assert.equal(linkName("https://user:token@invalid.example/a"),"");
  assert.equal(linkName("file:///file.zip"),"");
});
