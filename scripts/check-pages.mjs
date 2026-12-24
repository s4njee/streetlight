// The pages' own scripts must parse, and the viewer page's bridge must behave (check-bridge.mjs).
import {readFileSync, readdirSync} from 'node:fs';
import vm from 'node:vm';
let scripts=0;
for(const folder of readdirSync(new URL('../web/',import.meta.url))) {
  for(const file of readdirSync(new URL(`../web/${folder}/`,import.meta.url)).filter(f=>f.endsWith('.html'))) {
    const html=readFileSync(new URL(`../web/${folder}/${file}`,import.meta.url),'utf8');
    for(const [,attributes,code] of html.matchAll(/<script([^>]*)>([\s\S]*?)<\/script>/g)) {
      if(/src=|application\/json/.test(attributes)) continue;
      new vm.Script(code,{filename:`${folder}/${file}`}); scripts++;
    }
  }
}
if(!scripts) throw new Error('no scripts found');
console.log(`PASS: ${scripts} scripts parse`);
await import('./check-bridge.mjs');
