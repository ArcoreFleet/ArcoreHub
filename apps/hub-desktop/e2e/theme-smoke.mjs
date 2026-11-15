// Isolated theme integration test; creates no user notes/tasks and deletes no data.
import {spawn,execFileSync} from 'node:child_process';
import {join,resolve} from 'node:path';
import {connectPage,devtoolsPort,waitFor} from './cdp.mjs';
const root=resolve(import.meta.dirname,'../../..');
const instance='th'+Date.now().toString().replace(/\d/g,c=>String.fromCharCode(97+Number(c)));
const env={...process.env,ARCORE_DEV_INSTANCE:instance,WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS:'--remote-debugging-port=0'};
const since=Date.now()-1000;const pages=[];let original,main;
const hub=spawn(join(root,'target/debug/ArcoreHub.exe'),[],{env,stdio:'ignore',windowsHide:true});
const check=(ok,label)=>{if(!ok)throw Error(label);console.log('PASS '+label);};
try {
 const port=await devtoolsPort(join(process.env.LOCALAPPDATA,'com.arcore.hub'),since);
 main=await connectPage(port,u=>u.startsWith('http://tauri.localhost')&&!u.includes('portal.html'));pages.push(main);
 original=await main.evaluate('localStorage.getItem("arcore.theme")');
 await waitFor(()=>main.evaluate('document.querySelectorAll("#spokes .spoke").length >= 3'),'builtins');
 await main.evaluate('window.__TAURI_INTERNALS__.invoke("hub_theme",{choice:"light"})');
 for(const name of ['notes','api','jobs']) {
  const id='com.arcore.sample-'+name;
  await main.evaluate(`window.__TAURI_INTERNALS__.invoke('open_spoke',{appId:${JSON.stringify(id)}})`);
  const spokePort=await devtoolsPort(join(process.env.LOCALAPPDATA,'Arcore','dev'+instance,'webview',id),since);
  const page=await connectPage(spokePort,'http://spoke.localhost');pages.push(page);
  await waitFor(()=>page.evaluate('!!window.Arcore?.theme && !!document.querySelector("#app-theme")'),'theme picker');
  check(await page.evaluate('document.documentElement.dataset.theme==="light" && getComputedStyle(document.body).backgroundColor==="rgb(251, 251, 252)"'),name+' inherits light with light background');
 }
 const [notes,tasks,jobs]=pages.slice(1);
 await notes.evaluate('Arcore.theme.set("light")');
 await main.evaluate('window.__TAURI_INTERNALS__.invoke("hub_theme",{choice:"dark"})');
 await waitFor(()=>tasks.evaluate('document.documentElement.dataset.theme==="dark"'),'tasks follow');
 check(await notes.evaluate('document.documentElement.dataset.theme==="light"'),'Notes override survives Hub dark');
 check(await tasks.evaluate('getComputedStyle(document.body).backgroundColor==="rgb(21, 22, 26)"'),'Tasks dark background');
 check(await jobs.evaluate('document.documentElement.dataset.theme==="dark"'),'Jobs follows Hub dark');
 await notes.evaluate('location.reload(); true');
 await waitFor(()=>notes.evaluate('!!window.Arcore?.theme'),'reload');
 check(await notes.evaluate('Arcore.theme.get().then(t=>t.preference==="light"&&t.resolved==="light")'),'Notes override persists after reload');
 await notes.evaluate('Arcore.theme.set("hub")');
 check(await notes.evaluate('document.documentElement.dataset.theme==="dark"'),'Follow Hub restores inheritance');
 check(await notes.evaluate('window.__TAURI_INTERNALS__.invoke("hub_theme",{choice:"light"}).then(()=>false,()=>true)'),'Spoke cannot change master theme');
 check(await notes.evaluate('Arcore.theme.set("invalid").then(()=>false,()=>true)'),'Invalid choice rejected');
 await main.evaluate('window.__TAURI_INTERNALS__.invoke("hub_theme",{choice:"light"})');
 await waitFor(()=>notes.evaluate('document.documentElement.dataset.theme==="light"'),'follow light');
 check(true,'Master switch updates follower after clearing override');
} finally {
 if(main && original!==undefined)try{await main.evaluate(`window.__TAURI_INTERNALS__.invoke('hub_theme',{choice:${JSON.stringify(original==='light'?'light':'dark')}})`);}catch{}
 pages.forEach(p=>p.close());hub.kill();
 try {const status=JSON.parse(execFileSync(join(root,'target/debug/arcore-runtime-probe.exe'),['runtime.status'],{env,encoding:'utf8'}));execFileSync('taskkill',['/F','/PID',String(status.pid)],{stdio:'ignore'});}catch{}
}

