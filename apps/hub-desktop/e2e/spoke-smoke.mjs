// End-to-end smoke test for spoke windows (UI-01, GATE-02 from inside real WebViews).
//
// Usage (from the repo root, after building with the embedded frontend):
//   node apps/hub-desktop/e2e/spoke-smoke.mjs [--screenshots <dir>]
//
// Launches the real ArcoreHub.exe on an isolated dev instance ("e2e") with WebView2
// remote debugging on a random local port, then drives the Hub and spoke windows over
// the Chrome DevTools Protocol. No third-party dependencies (Node 24 WebSocket).

import { spawn, execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, rmSync, writeFileSync, unlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { randomUUID } from "node:crypto";
import { connectPage as connect, devtoolsPort, sleep, waitFor } from "./cdp.mjs";
import { join, resolve } from "node:path";

const repo = resolve(import.meta.dirname, "..", "..", "..");
// ARCORE_TARGET_DIR runs the test against builds in another cargo target folder, for
// example when a running dev Hub holds the binaries in `target/debug` locked.
const targetDir = process.env.ARCORE_TARGET_DIR ?? join(repo, "target");
const exe = join(targetDir, "debug", "ArcoreHub.exe");
const probeExe = join(targetDir, "debug", "arcore-runtime-probe.exe");
const instance = "smoke";
const local = process.env.LOCALAPPDATA;
const spokeWebviewRoot = join(local, "Arcore", `dev${instance}`, "webview");
const hubWebviewRoot = join(local, "com.arcore.hub");
const shotsIdx = process.argv.indexOf("--screenshots");
const shotsDir = shotsIdx > 0 ? resolve(process.argv[shotsIdx + 1]) : null;

const NOTES_ROW = '#storage-rows tr[data-app-id="com.arcore.sample-notes"]';
const results = [];
const check = (name, ok, detail = "") => {
  results.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` - ${detail}` : ""}`);
};
const connectPage = (port, prefix) => connect(port, prefix, shotsDir);
// The Hub window, not the portal (both are served from tauri.localhost).
const HUB_PAGE = (url) => url.startsWith("http://tauri.localhost") && !url.includes("portal.html");

function probe(...args) {
  try {
    return execFileSync(probeExe, args, { env: { ...process.env, ARCORE_DEV_INSTANCE: instance }, encoding: "utf8" });
  } catch {
    return null;
  }
}

function stopRuntime() {
  const out = probe("runtime.status");
  if (out) {
    try {
      execFileSync("taskkill", ["/F", "/PID", String(JSON.parse(out).pid)]);
    } catch {
      /* already gone */
    }
  }
}

// Expression helpers evaluated inside pages.
const tryInvoke = (cmd, args) => `
  window.__TAURI_INTERNALS__.invoke(${JSON.stringify(cmd)}, ${JSON.stringify(args)})
    .then(() => "allowed", (e) => "denied: " + String(e))`;

function launchHub() {
  return spawn(exe, [], {
    env: {
      ...process.env,
      ARCORE_DEV_INSTANCE: instance,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=0",
    },
    stdio: "ignore",
  });
}

function jobViaProbe(id) {
  const out = probe("spoke.delegate", JSON.stringify({ app_id: "com.arcore.sample-jobs", op: "jobs.get", args: { id } }));
  return out ? JSON.parse(out) : null;
}

async function openSpoke(main, name, appId, since) {
  await main.evaluate(`[...document.querySelectorAll("#spokes .spoke")].find(b => b.textContent.includes(${JSON.stringify(name)})).click()`);
  const port = await devtoolsPort(join(spokeWebviewRoot, appId), since);
  const page = await connectPage(port, "http://spoke.localhost");
  await waitFor(() => page.evaluate(`typeof window.Arcore === "object"`), `${name} ready`);
  return { page, port };
}

let hub;
let testRecoveryFile;
try {
  if (!existsSync(exe)) throw new Error(`${exe} not found; build with --features arcore-hub/custom-protocol`);
  stopRuntime();
  rmSync(join(local, "Arcore", `dev${instance}`), { recursive: true, force: true });
  const since = Date.now() - 1000;

  hub = launchHub();

  // Hub window
  const hubPort = await devtoolsPort(hubWebviewRoot, since);
  const main = await connectPage(hubPort, HUB_PAGE);
  const names = await waitFor(
    () => main.evaluate(`[...document.querySelectorAll("#spokes .spoke strong")].map(e => e.textContent)`).then((n) => n.length === 3 && n),
    "spoke list in Hub",
  );
  check("Hub lists the three sample spokes from the runtime", ["Sample Notes", "Sample Jobs", "Sample Tasks"].every((n) => names.includes(n)), names.join(", "));
  check("Hub shows runtime connected", (await main.evaluate(`document.querySelector("#runtime").className`)).includes("ok"));
  const storageSummary = await waitFor(() => main.evaluate(`document.querySelector("#storage-summary").textContent.includes("free of") ? document.querySelector("#storage-summary").textContent : null`), "storage summary");
  check("Storage card shows app space and free disk space", /Hub apps use .+\. .+ free of .+ on this disk\./.test(storageSummary), storageSummary);
  check("Storage card lists every installed app", await main.evaluate(`document.querySelectorAll("#storage-rows tr").length >= 3 && ["Sample Notes", "Sample Jobs", "Sample Tasks"].every(n => [...document.querySelectorAll("#storage-rows th")].some(h => h.textContent === n))`));
  check("Storage card splits database, previous copies, files and cache", await main.evaluate(`[...document.querySelectorAll(".usage-table thead th")].map(h => h.textContent).join("|") === "App|Database|Previous copies|Files|Cache|Total" && document.querySelectorAll("#storage-parts .seg").length === 4 && document.querySelectorAll("#storage-disk-legend .legend-item").length === 3`));
  check("Notification bell starts with no alerts", await main.evaluate(`document.querySelector("#notif-bell") !== null && document.querySelector("#notif-count").hidden && document.querySelectorAll("#notif-list .notif").length === 0`));
  const channelSelect = 'select[aria-label="Update channel for Sample Notes"]';
  check("Release channel defaults to Stable", await main.evaluate(`document.querySelector(${JSON.stringify(channelSelect)}).value === "stable"`));
  await main.evaluate(`(() => { const s = document.querySelector(${JSON.stringify(channelSelect)}); s.value = "beta"; s.dispatchEvent(new Event("change")); })()`);
  await waitFor(() => main.evaluate(`window.__TAURI_INTERNALS__.invoke("release_preferences").then(p => p["com.arcore.sample-notes"] === "beta")`), "Beta channel saved");
  check("Hub saves Beta channel preference", true);
  await main.screenshot("hub");

  // Open Sample Notes
  await main.evaluate(`[...document.querySelectorAll("#spokes .spoke")].find(b => b.textContent.includes("Sample Notes")).click()`);
  const notesPort = await devtoolsPort(join(spokeWebviewRoot, "com.arcore.sample-notes"), since);
  const notes = await connectPage(notesPort, "http://spoke.localhost");
  await waitFor(() => notes.evaluate(`typeof window.Arcore === "object" && document.querySelector("#status").textContent.length > 0`), "notes app ready");
  check("Sample Notes opens in its own WebView2 data directory", notesPort !== hubPort, `hub port ${hubPort}, notes port ${notesPort}`);

  // UI-01: create, edit, delete
  const title = `E2E note ${Date.now()}`;
  await notes.evaluate(`
    document.querySelector("#title").value = ${JSON.stringify(title)};
    document.querySelector("#body").value = "created by spoke-smoke";
    document.querySelector("#editor").requestSubmit(); true`);
  await waitFor(() => notes.evaluate(`[...document.querySelectorAll("#notes h2")].some(h => h.textContent === ${JSON.stringify(title)})`), "created note in list");
  check("UI-01 create note through app storage", true);
  await notes.screenshot("notes");

  await notes.evaluate(`[...document.querySelectorAll("#notes li")].find(li => li.querySelector("h2").textContent === ${JSON.stringify(title)}).querySelector("button").click(); true`);
  await notes.evaluate(`document.querySelector("#title").value = ${JSON.stringify(title + " (edited)")}; document.querySelector("#editor").requestSubmit(); true`);
  await waitFor(() => notes.evaluate(`[...document.querySelectorAll("#notes h2")].some(h => h.textContent === ${JSON.stringify(title + " (edited)")})`), "edited note");
  check("UI-01 edit note", true);

  const rows = await notes.evaluate(`Arcore.storage.query("SELECT count(*) FROM notes WHERE title = ?1", [${JSON.stringify(title + " (edited)")}]).then(r => r.rows[0][0])`);
  check("Note is readable back from storage", rows === 1, `count=${rows}`);

  // Trusted recovery setup and real generation activation. No secret is printed or
  // captured in screenshots. Simulate the password-manager/save-file alternative.
  const protection = (action, extra = {}) => main.evaluate(`window.__TAURI_INTERNALS__.invoke("protection_request", {action:${JSON.stringify(action)},payload:${JSON.stringify({app_id:"com.arcore.sample-notes",...extra})}})`);
  await main.evaluate(`document.querySelector('[aria-label="Storage and recovery for Sample Notes"]').click(); true`);
  await waitFor(() => main.evaluate(`document.querySelector("#protection-status").textContent.includes("Standard storage")`), "standard storage default");
  check("New app storage defaults to standard", true);
  await main.evaluate(`document.querySelector("#protection-enable").click(); true`);
  await waitFor(() => main.evaluate(`document.querySelector("#recovery-code").value.startsWith("ARCORE1-")`), "recovery setup");
  check("Encryption confirmation requires saved key and acknowledgment", await main.evaluate(`document.querySelector("#recovery-confirm").disabled`));
  let recoveryCode = await main.evaluate(`document.querySelector("#recovery-code").value`);
  testRecoveryFile = join(tmpdir(), `arcore-recovery-test-${randomUUID()}.txt`);
  writeFileSync(testRecoveryFile, recoveryCode, {flag:"wx",mode:0o600});
  recoveryCode = readFileSync(testRecoveryFile,"utf8");
  await main.evaluate(`(() => { document.querySelector("#recovery-verify").value=${JSON.stringify(recoveryCode)}; for(const id of ["recovery-saved","recovery-ack"]) {const e=document.getElementById(id); e.checked=true; e.dispatchEvent(new Event("input"));} document.querySelector("#recovery-confirm").click(); })()`);
  await waitFor(() => main.evaluate(`document.querySelector("#protection-status").textContent.includes("Encryption enabled")`), "encrypted activation");
  const encryptedStatus = await protection("status");
  check("Encrypted generation activates with recovery metadata", encryptedStatus.storage.encrypted && encryptedStatus.storage.recovery_available);
  check("Recovery code is cleared from the settings screen", await main.evaluate(`document.querySelector("#recovery-code").value === "" && document.querySelector("#recovery-verify").value === ""`));
  check("Records survive encryption conversion", await notes.evaluate(`Arcore.storage.query("SELECT count(*) FROM notes").then(r=>r.rows[0][0]===1)`));
  const activeDir = join(local,"Arcore",`dev${instance}`,"authorities","dev-local","accounts","local","apps","com.arcore.sample-notes","database","generations",encryptedStatus.storage.generation);
  check("Active encrypted database is not plaintext", !readFileSync(join(activeDir,"data.db")).subarray(0,15).equals(Buffer.from("SQLite format 3")));
  stopRuntime();
  // Only the disposable smoke instance's selected local key is removed.
  if (!resolve(activeDir).startsWith(resolve(join(local,"Arcore",`dev${instance}`)) + "\\")) throw new Error("test path escaped instance");
  unlinkSync(join(activeDir,"key.sealed"));
  await main.evaluate(`document.querySelector("#protection-recover").click(); document.querySelector("#restore-code").value=${JSON.stringify(recoveryCode)}; document.querySelector("#restore-confirm").click(); true`);
  await waitFor(() => main.evaluate(`document.querySelector("#protection-status").textContent.includes("recovery configured") && !document.querySelector("#protection-dialog").hasAttribute("aria-busy")`), "recovery resealed key").catch(async () => { throw new Error("Recovery UI: " + await main.evaluate(`document.querySelector("#protection-error").textContent`)); });
  check("Recovery screen restores missing local key without replacing data", existsSync(join(activeDir,"key.sealed")) && await notes.evaluate(`Arcore.storage.query("SELECT count(*) FROM notes").then(r=>r.rows[0][0]===1)`));
  recoveryCode = ""; unlinkSync(testRecoveryFile); testRecoveryFile = null;
  await main.evaluate(`document.querySelector("#protection-disable").click(); const a=document.querySelector("#standard-ack"); a.checked=true; a.dispatchEvent(new Event("input")); document.querySelector("#standard-confirm").click(); true`);
  await waitFor(() => main.evaluate(`document.querySelector("#protection-status").textContent.includes("Standard storage is active")`), "standard conversion");
  check("Standard conversion preserves data and previous encrypted snapshot", !(await protection("status")).storage.encrypted && existsSync(join(activeDir,"data.db")) && await notes.evaluate(`Arcore.storage.query("SELECT count(*) FROM notes").then(r=>r.rows[0][0]===1)`));
  await main.screenshot("recovery-settings");

  // Old copies: the first (unencrypted) generation and the previous encrypted one are
  // kept. The bell alerts about the unencrypted one; the dialog can delete them.
  const gensDir = join(local, "Arcore", `dev${instance}`, "authorities", "dev-local", "accounts", "local", "apps", "com.arcore.sample-notes", "database", "generations");
  // Columns of a row: 1 app, 2 database, 3 previous copies, 4 files, 5 cache, 6 total.
  const storageCell = (col) => main.evaluate(`document.querySelector(${JSON.stringify(`${NOTES_ROW} > :nth-child(${col})`)}).textContent`);
  await main.evaluate(`window.dispatchEvent(new Event("storage-changed")); true`);
  await waitFor(async () => (await storageCell(3)) !== "0 B", "previous copies shown in the Storage card");
  check("Storage card shows the previous copies and the database separately", (await storageCell(3)) !== "0 B" && (await storageCell(2)) !== "0 B", `database ${await storageCell(2)}, previous copies ${await storageCell(3)}`);
  check("Three generations exist before cleanup", readdirSync(gensDir).length === 3, String(readdirSync(gensDir).length));
  const retiredText = await main.evaluate(`document.querySelector("#protection-retired-text").textContent`);
  check("Dialog lists the previous copies", retiredText.includes("1 unencrypted copy") && retiredText.includes("1 encrypted copy"), retiredText.slice(0, 90));
  const alertTitle = await waitFor(() => main.evaluate(`document.querySelector("#notif-list .notif.warning strong")?.textContent ?? null`), "old-copy alert");
  check("Bell raises an alert for the old unencrypted copy", alertTitle.includes("unencrypted copy"), alertTitle);
  check("Bell shows one unread alert", await main.evaluate(`!document.querySelector("#notif-count").hidden && document.querySelector("#notif-count").textContent === "1"`));
  await main.evaluate(`document.querySelector("#protection-close").click(); document.querySelector("#notif-bell").click(); true`);
  await sleep(300);
  await main.screenshot("notifications");
  check("Opening the bell marks alerts read", await waitFor(() => main.evaluate(`document.querySelector("#notif-count").hidden`), "badge cleared").catch(async (e) => {
    const state = await main.evaluate(`(async () => JSON.stringify({ badge: document.querySelector("#notif-count").textContent, badgeHidden: document.querySelector("#notif-count").hidden, panelHidden: document.querySelector("#notif-panel").hidden, items: [...document.querySelectorAll("#notif-list .notif")].map(n => n.className + ": " + n.querySelector("strong").textContent), stored: await window.__TAURI_INTERNALS__.invoke("notifications_list") }))()`);
    throw new Error(e.message + " " + state);
  }));
  await main.evaluate(`document.querySelector("#notif-list .notif button.primary").click(); true`);
  await waitFor(() => main.evaluate(`document.querySelector("#protection-dialog").open && document.querySelector("#protection-title").textContent.includes("Sample Notes") && !document.querySelector("#cleanup-plaintext").hidden && !document.querySelector("#protection-dialog").hasAttribute("aria-busy")`), "Review opens the storage screen");
  check("The alert's Review button opens Storage & recovery", true);

  await main.evaluate(`document.querySelector("#cleanup-plaintext").click(); true`);
  check("Deleting copies needs an explicit acknowledgment", await main.evaluate(`document.querySelector("#cleanup-confirm").disabled`));
  await main.evaluate(`(() => { const a = document.querySelector("#cleanup-ack"); a.checked = true; a.dispatchEvent(new Event("input")); document.querySelector("#cleanup-confirm").click(); })()`);
  await waitFor(() => main.evaluate(`document.querySelector("#protection-status").textContent.includes("Old unencrypted copies deleted")`), "plaintext cleanup").catch(async (e) => { throw new Error(e.message + ": " + await main.evaluate(`document.querySelector("#protection-error").textContent + " | " + document.querySelector("#protection-status").textContent`)); });
  check("Unencrypted copy deleted, encrypted copy and active data kept", readdirSync(gensDir).length === 2 && existsSync(join(activeDir, "data.db")), String(readdirSync(gensDir).length));
  check("Records survive cleanup", await notes.evaluate(`Arcore.storage.query("SELECT count(*) FROM notes").then(r=>r.rows[0][0]===1)`));
  check("The alert clears once the copy is gone", await waitFor(() => main.evaluate(`document.querySelectorAll("#notif-list .notif").length === 0`), "alert cleared"));
  await main.screenshot("cleanup-done");
  await waitFor(() => main.evaluate(`!document.querySelector("#protection-dialog").hasAttribute("aria-busy")`), "dialog idle");
  await main.evaluate(`document.querySelector("#cleanup-all").click(); (() => { const a = document.querySelector("#cleanup-ack"); a.checked = true; a.dispatchEvent(new Event("input")); document.querySelector("#cleanup-confirm").click(); })(); true`);
  await waitFor(() => main.evaluate(`document.querySelector("#protection-status").textContent.includes("Previous copies deleted")`), "full cleanup").catch(async (e) => { throw new Error(e.message + ": " + await main.evaluate(`document.querySelector("#protection-error").textContent + " | " + document.querySelector("#protection-status").textContent`)); });
  check("Deleting all previous copies leaves only the active generation", readdirSync(gensDir).length === 1 && !existsSync(join(activeDir, "data.db")), String(readdirSync(gensDir).length));
  check("Records survive deleting every previous copy", await notes.evaluate(`Arcore.storage.query("SELECT count(*) FROM notes").then(r=>r.rows[0][0]===1)`));
  await waitFor(async () => (await storageCell(3)) === "0 B", "previous copies cleared in the Storage card");
  check("Storage card shows no previous copies after cleanup", (await storageCell(3)) === "0 B" && (await storageCell(2)) !== "0 B");
  check("Nothing left to clean up", await main.evaluate(`document.querySelector("#protection-retired").hidden`));
  await main.evaluate(`document.querySelector("#protection-close").click(); true`);
  check("Native backend refuses unsupported protection changes", !(await main.evaluate(`window.__TAURI_INTERNALS__.invoke("protection_request",{action:"status",payload:{app_id:"com.arcore.sample-api"}})`)).supported);

  await notes.evaluate(`[...document.querySelectorAll("#notes li")].find(li => li.querySelector("h2").textContent.startsWith(${JSON.stringify(title)})).querySelectorAll("button")[1].click(); true`);
  await waitFor(() => notes.evaluate(`![...document.querySelectorAll("#notes h2")].some(h => h.textContent.startsWith(${JSON.stringify(title)}))`), "deleted note");
  check("UI-01 delete note", true);

  // GATE-02 from inside the spoke page
  for (const cmd of ["runtime_status", "list_spokes", "open_spoke", "release_preferences", "set_release_channel", "protection_request", "save_recovery_key"]) {
    const r = await notes.evaluate(tryInvoke(cmd, { appId: "com.arcore.sample-jobs" }));
    check(`Spoke cannot call Hub command ${cmd}`, r.startsWith("denied"), r);
  }
  const ctl = await notes.evaluate(tryInvoke("spoke_call", { op: "runtime.status", args: {} }));
  check("Spoke cannot reach runtime control ops", ctl.startsWith("denied"), ctl);
  const spoof = await notes.evaluate(`
    window.__TAURI_INTERNALS__.invoke("spoke_call", { op: "storage.query", args: { sql: "SELECT name FROM sqlite_master WHERE name = 'notes'" }, app_id: "com.arcore.sample-jobs" })
      .then(r => JSON.stringify(r.rows), e => "denied: " + e)`);
  check("Caller-supplied app_id is ignored (identity stays Sample Notes)", spoof === '[["notes"]]', spoof);
  const attach = await notes.evaluate(`Arcore.storage.execute("ATTACH DATABASE 'x.db' AS x").then(() => "allowed", e => "denied: " + e)`);
  check("ATTACH is refused", attach.startsWith("denied"), attach);
  // CSP enforcement, observed through the browser's own violation reports.
  // (DevTools evaluation itself can bypass CSP, so each check triggers the policy
  // from page-level mechanisms and records securitypolicyviolation events.)
  await notes.evaluate(`window.__cspViolations = []; document.addEventListener("securitypolicyviolation", e => window.__cspViolations.push(e.effectiveDirective + " " + e.blockedURI)); true`);
  // Same-origin fetches are allowed (pages reach their own service routes), but they
  // only ever see this spoke's package; other origins are blocked by CSP.
  const fetchResult = (url) => notes.evaluate(`fetch(${JSON.stringify(url)}).then(r => "status " + r.status, e => "blocked: " + e.message)`);
  const crossFile = await fetchResult("/../sample-jobs/app.js");
  check("Same-origin fetch cannot read another spoke's files", crossFile === "status 404", crossFile);
  // Sample Notes has no service routes, so /api/info/ is just one of its own
  // client-side paths (the app shell), never Sample Tasks' service.
  const otherService = await notes.evaluate(`fetch("/api/info/").then(async r => r.status + " " + r.headers.get("content-type") + " " + (await r.text()).includes('"pid"'))`);
  check("A spoke without a service cannot reach another spoke's service", otherService.startsWith("200 text/html") && otherService.endsWith("false"), otherService);
  const remote = await fetchResult("https://example.com/");
  check("Spoke fetch to another origin is blocked", remote.startsWith("blocked"), remote);
  const inline = await notes.evaluate(`new Promise(res => { const s = document.createElement("script"); s.textContent = "window.__inlineRan = true"; document.head.append(s); setTimeout(() => res(window.__inlineRan === true ? "ran" : "blocked"), 300); })`);
  check("Spoke CSP blocks inline script", inline === "blocked", inline);
  const remoteScript = await notes.evaluate(`new Promise(res => { const s = document.createElement("script"); s.src = "https://example.com/x.js"; s.onload = () => res("loaded"); s.onerror = () => res("blocked"); document.head.append(s); })`);
  check("Spoke CSP blocks remote scripts", remoteScript === "blocked", remoteScript);
  const violations = await notes.evaluate(`window.__cspViolations`);
  check("Browser reported CSP violations for connect-src and script-src",
    violations.some(v => v.startsWith("connect-src")) && violations.some(v => v.startsWith("script-src")), violations.join(" | "));
  await notes.evaluate(`location.href = "https://example.com/"; true`).catch(() => {});
  await sleep(1500);
  const where = await notes.evaluate(`location.host`);
  check("Navigation away from the spoke origin is blocked", where === "spoke.localhost", where);
  const popup = await notes.evaluate(`String(window.open("https://example.com/"))`);
  check("New windows are refused", popup === "null", popup);

  // Sample Jobs: undeclared capability denied in the UI
  await main.evaluate(`[...document.querySelectorAll("#spokes .spoke")].find(b => b.textContent.includes("Sample Jobs")).click()`);
  const jobsPort = await devtoolsPort(join(spokeWebviewRoot, "com.arcore.sample-jobs"), since);
  const jobs = await connectPage(jobsPort, "http://spoke.localhost");
  await waitFor(() => jobs.evaluate(`typeof window.Arcore === "object"`), "jobs app ready");
  await jobs.evaluate(`document.querySelector("#probe").click(); true`);
  const jobsResult = await waitFor(() => jobs.evaluate(`document.querySelector("#result").textContent`), "jobs probe result");
  check("Sample Jobs is denied storage it did not request", jobsResult.startsWith("Denied as expected"), jobsResult);
  await jobs.screenshot("jobs");
  // Sample Tasks: a spoke with its own native service, reached by plain fetch("/api/...").
  await main.evaluate(`[...document.querySelectorAll("#spokes .spoke")].find(b => b.textContent.includes("Sample Tasks")).click()`);
  const tasksPort = await devtoolsPort(join(spokeWebviewRoot, "com.arcore.sample-api"), since);
  const tasks = await connectPage(tasksPort, "http://spoke.localhost");
  const firstStatus = await waitFor(() => tasks.evaluate(`document.querySelector("#status").textContent`), "Sample Tasks loaded");
  check("Sample Tasks page reaches its service on first open", firstStatus === "No tasks yet.", firstStatus);
  const backendLine = await waitFor(() => tasks.evaluate(`document.querySelector("#backend").textContent`), "backend info");
  check("Service answers with its own process and private data folder",
    /Backend process \d+/.test(backendLine) && backendLine.includes("com.arcore.sample-api"), backendLine);
  const taskTitle = `E2E task ${Date.now()}`;
  await tasks.evaluate(`document.querySelector("#title").value = ${JSON.stringify(taskTitle)}; document.querySelector("#add").requestSubmit(); true`);
  const taskId = await waitFor(
    () => tasks.evaluate(`[...document.querySelectorAll("#tasks li")].find(li => li.textContent.includes(${JSON.stringify(taskTitle)}))?.dataset.taskId ?? null`),
    "task added through the service",
  );
  check("Create a task through the UI (POST /api/tasks/)", Boolean(taskId), `id ${taskId}`);
  await tasks.evaluate(`document.querySelector('#tasks li[data-task-id="${taskId}"] input').click(); true`);
  const done = await waitFor(
    () => tasks.evaluate(`fetch("/api/tasks/").then(r => r.json()).then(ts => ts.find(t => t.id === ${taskId})?.done === true || null)`),
    "task marked done",
  );
  check("Update a task through the UI (PATCH)", done === true);
  await tasks.screenshot("tasks");

  const echo = await tasks.evaluate(`(async () => {
    document.cookie = "mine=1";
    const big = new Uint8Array(3 * 1024 * 1024);
    for (let i = 0; i < big.length; i++) big[i] = (i * 31) % 251;
    const res = await fetch("/api/echo/", { method: "POST", headers: { "Content-Type": "application/x-test" }, body: big });
    const back = new Uint8Array(await res.arrayBuffer());
    let same = back.length === big.length;
    for (let i = 0; same && i < big.length; i += 4093) same = back[i] === big[i];
    return { status: res.status, same, len: back.length, sawCookie: res.headers.get("x-saw-cookie"),
      csp: res.headers.get("content-security-policy"), type: res.headers.get("content-type"),
      cookies: document.cookie };
  })()`);
  check("3 MiB request and response bodies cross the WebView, Hub, runtime and service intact",
    echo.status === 200 && echo.same && echo.type === "application/x-test", JSON.stringify({ status: echo.status, len: echo.len, same: echo.same }));
  check("Cookies are not forwarded to the service", echo.sawCookie === "false", echo.sawCookie);
  check("Service cannot replace the window CSP or set cookies",
    (echo.csp || "").startsWith("default-src 'self'") && !echo.cookies.includes("tracker"), `${echo.csp} | cookies=${echo.cookies}`);

  await tasks.evaluate(`document.querySelector('#tasks li[data-task-id="${taskId}"] button').click(); true`);
  await waitFor(() => tasks.evaluate(`!document.querySelector('#tasks li[data-task-id="${taskId}"]')`), "task deleted");
  check("Delete a task through the UI (DELETE)", true);
  const svc = JSON.parse(probe("runtime.status") || "{}").services ?? [];
  check("Runtime reports the running service", svc.some((x) => x.app_id === "com.arcore.sample-api"), JSON.stringify(svc));

  check("Each spoke has a separate WebView2 data directory", new Set([hubPort, notesPort, jobsPort, tasksPort]).size === 4);

  // GATE-04 / JOB-07 through the real UI: start a job, kill the Hub, reconnect.
  await jobs.evaluate(`document.querySelector("#to").value = "60"; document.querySelector("#step").value = "0.25"; document.querySelector("#submit").requestSubmit(); true`);
  const jobId = await waitFor(
    () => jobs.evaluate(`(() => { const li = document.querySelector('#jobs li[data-state="running"]'); return li && li.querySelector("progress").value > 0 ? li.dataset.jobId : null; })()`),
    "job running in Sample Jobs UI",
  );
  check("JOB-07 job starts from the Sample Jobs UI and reports progress", Boolean(jobId), jobId);
  await jobs.screenshot("jobs-running");
  for (const c of [main, notes, jobs, tasks]) c.close();

  const before = jobViaProbe(jobId);
  execFileSync("taskkill", ["/F", "/PID", String(hub.pid)]); // Hub only; the runtime is not a tree child we kill
  hub = null;
  await sleep(3000);
  const during = jobViaProbe(jobId);
  check("Runtime keeps running the job after the Hub is closed",
    during?.state === "running" && during.progress > before.progress,
    `progress ${before?.progress} -> ${during?.progress}`);

  const since2 = Date.now() - 500;
  hub = launchHub();
  const hubPort2 = await devtoolsPort(hubWebviewRoot, since2);
  const main2 = await connectPage(hubPort2, HUB_PAGE);
  await waitFor(() => main2.evaluate(`document.querySelectorAll("#spokes .spoke").length === 3`), "Hub relaunched");
  check("Release channel survives Hub restart", await main2.evaluate(`document.querySelector(${JSON.stringify(channelSelect)}).value === "beta"`));
  const { page: jobs2 } = await openSpoke(main2, "Sample Jobs", "com.arcore.sample-jobs", since2);
  const reconnected = await waitFor(
    () => jobs2.evaluate(`(() => { const li = document.querySelector('#jobs li[data-job-id=${JSON.stringify(jobId)}]'); return li && li.dataset.state === "running" ? li.querySelector("progress").value : null; })()`),
    "reopened Hub shows the running job",
  );
  check("GATE-04 reopened Hub reconnects to the same running job", reconnected > during.progress, `progress ${reconnected}`);
  await jobs2.evaluate(`document.querySelector('#jobs li[data-job-id=${JSON.stringify(jobId)}] button').click(); true`);
  await waitFor(() => jobs2.evaluate(`document.querySelector('#jobs li[data-job-id=${JSON.stringify(jobId)}]')?.dataset.state === "cancelled"`), "job cancelled from UI");
  check("Job cancelled from the UI reaches the cancelled state", true);
  await jobs2.screenshot("jobs-cancelled");
  // Portal (PRT-01..04): live state, multi-open, groups, close, and isolation.
  const NOTES = "com.arcore.sample-notes", JOBS = "com.arcore.sample-jobs", TASKS = "com.arcore.sample-api";
  const state = async () => Object.fromEntries((await main2.evaluate(`window.__TAURI_INTERNALS__.invoke("hub_state")`)).map((a) => [a.app_id, a]));
  for (const cmd of ["hub_state", "open_spokes", "close_spoke", "save_group", "show_portal"]) {
    const r = await jobs2.evaluate(tryInvoke(cmd, { appIds: [NOTES], appId: NOTES, name: "x" }));
    check(`Spoke cannot call portal command ${cmd}`, r.startsWith("denied"), r.split(String.fromCharCode(10))[0]);
  }
  await main2.evaluate(`document.querySelector("#portal").click(); true`);
  const portal = await connectPage(hubPort2, "http://tauri.localhost/portal.html");
  await waitFor(() => portal.evaluate(`document.querySelectorAll("#apps .app").length === 3`), "portal app list");
  const before2 = await state();
  check("Portal shows live state: Sample Jobs open, Sample Tasks backend still running with its window closed",
    before2[JOBS].open && !before2[NOTES].open && !before2[TASKS].open && before2[TASKS].service_running,
    JSON.stringify(Object.values(before2).map((a) => [a.name, a.open, a.service_running, a.active_jobs])));
  await waitFor(() => portal.evaluate(`document.querySelector('#apps .app[data-app-id="${JOBS}"] .badge.open') !== null`), "portal refreshed");
  const badges = await portal.evaluate(`[...document.querySelectorAll("#apps .app")].map(li => li.querySelector(".name").textContent + ":" + [...li.querySelectorAll(".badge")].map(b => b.textContent).join("+")).join(" | ")`);
  check("Portal rows show Open and Backend badges", badges.includes("Sample Jobs:Open") && badges.includes("Sample Tasks:Backend"), badges);
  const shortcut = await main2.evaluate(`window.__TAURI_INTERNALS__.invoke("portal_status")`);
  check("System-wide shortcut registered (or a clear message when taken)", shortcut.registered || Boolean(shortcut.error), JSON.stringify(shortcut));

  const pick = (ids) => portal.evaluate(`(() => { for (const id of ${JSON.stringify(ids)}) document.querySelector('#apps .app[data-app-id="' + id + '"] input').click(); return true; })()`);
  await pick([NOTES, TASKS]);
  const label = await portal.evaluate(`document.querySelector("#open-selected").textContent`);
  await portal.evaluate(`document.querySelector("#open-selected").click(); true`);
  await waitFor(async () => { const s = await state(); return s[NOTES].open && s[TASKS].open; }, "two apps opened from the portal");
  check("Open several apps at once from the portal", label === "Open 2 apps", label);

  await waitFor(() => portal.evaluate(`document.querySelector("#open-selected").textContent === "Open selected"`), "selection cleared after opening");
  await pick([NOTES, TASKS]);
  await portal.evaluate(`(() => { const n = document.querySelector("#group-name"); n.value = "Review"; n.dispatchEvent(new Event("input")); document.querySelector("#save-group").click(); return true; })()`);
  await waitFor(() => portal.evaluate(`Boolean(document.querySelector('#groups .group[data-group="Review"]'))`), "group saved");
  const groupFile = join(local, "Arcore", `dev${instance}`, "hub", "groups.json");
  const saved = existsSync(groupFile) ? JSON.parse(readFileSync(groupFile, "utf8")) : {};
  check("Save a named group (persisted)", JSON.stringify(saved.Review) === JSON.stringify([NOTES, TASKS]), JSON.stringify(saved));

  for (const id of [NOTES, TASKS]) {
    const closeBtn = `#apps .app[data-app-id="${id}"] button`;
    await waitFor(() => portal.evaluate(`document.querySelector('${closeBtn}') !== null`), `Close button for ${id}`);
    await portal.evaluate(`document.querySelector('${closeBtn}').click(); true`);
    await waitFor(async () => !(await state())[id].open, `${id} closed from the portal`);
  }
  check("Close app windows from the portal", true);
  await portal.evaluate(`document.querySelector('#groups .group[data-group="Review"] button').click(); true`);
  await waitFor(async () => { const s = await state(); return s[NOTES].open && s[TASKS].open && s[JOBS].open; }, "group opened");
  check("Open a saved group in one step", true);
  // Let the group's windows finish opening (they take focus, which hides the
  // portal), then show the portal and wait until it is really visible.
  await sleep(2000);
  const portalStatus = () => main2.evaluate(`window.__TAURI_INTERNALS__.invoke("portal_status")`);
  const shown = await waitFor(async () => {
    await main2.evaluate(`window.__TAURI_INTERNALS__.invoke("show_portal")`);
    await sleep(300);
    return (await portalStatus()).visible ? { visible: true } : null;
  }, "portal shown", 10000).catch(() => ({ visible: false }));
  await portal.screenshot("portal");
  await portal.evaluate(`document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); true`);
  const hidden = shown.visible && await waitFor(async () => !(await portalStatus()).visible || null, "portal hidden", 5000).catch(() => false);
  check("Escape hides the portal", hidden === true);
  // MCP bridge through the real portal (MCP-04..06): an agent's write appears as a
  // request, the portal shows itself, and the user's answer and Undo take effect.
  const mcpExe = join(targetDir, "debug", "arcore-hub-mcp.exe");
  const agent = spawn(mcpExe, [], { env: { ...process.env, ARCORE_DEV_INSTANCE: instance }, stdio: ["pipe", "pipe", "ignore"] });
  const NL = String.fromCharCode(10);
  const replies = new Map();
  let buf = "";
  agent.stdout.on("data", (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf(NL)) >= 0) {
      const line = buf.slice(0, i);
      buf = buf.slice(i + 1);
      try { const m = JSON.parse(line); if (m.id !== undefined) replies.set(m.id, m); } catch { /* ignore */ }
    }
  });
  let rpcId = 0;
  const rpc = (method, params) => { const id = ++rpcId; agent.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + NL); return id; };
  const answer = (id, ms = 30000) => waitFor(() => replies.get(id), `MCP reply ${id}`, ms);
  try {
    await answer(rpc("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "e2e-agent", version: "1" } }));
    const listed = await answer(rpc("tools/list", {}));
    check("MCP client lists Sample Tasks tools through ArcoreHub", listed.result.tools.some((t) => t.name === "sample-api__add_task"));
    await main2.evaluate(`window.__TAURI_INTERNALS__.invoke("hide_portal")`);
    const addId = rpc("tools/call", { name: "sample-api__add_task", arguments: { title: "Agent task" } });
    const shownForApproval = await waitFor(async () => (await portalStatus()).visible || null, "portal shown for approval", 15000).catch(() => false);
    check("A waiting approval opens the portal by itself", shownForApproval === true);
    const request = await waitFor(() => portal.evaluate(`(() => { const r = document.querySelector("#requests .request"); return r && !document.querySelector("#tab-agents").hidden ? r.textContent : null; })()`), "approval request in the portal");
    check("Portal shows who wants which tool, with the arguments", request.includes("e2e-agent") && request.includes("sample-api__add_task") && request.includes("Agent task"), request.slice(0, 120));
    await portal.screenshot("agents-request");
    await portal.evaluate(`[...document.querySelectorAll("#requests .request button")].find(b => b.textContent === "Always allow").click(); true`);
    const added = await answer(addId);
    check("Always allow lets the agent's call finish", added.result?.isError === false, added.result?.content?.[0]?.text);
    const second = await answer(rpc("tools/call", { name: "sample-api__add_task", arguments: { title: "Agent task 2" } }), 10000);
    check("The remembered grant applies to the next call", second.result?.isError === false, second.result?.content?.[0]?.text);
    await main2.evaluate(`window.__TAURI_INTERNALS__.invoke("show_portal")`);
    await portal.evaluate(`document.querySelector("#tab-agents-btn").click(); true`);
    await waitFor(() => portal.evaluate(`document.querySelectorAll("#activity .call").length >= 2`), "activity rows");
    await portal.screenshot("agents-activity");
    await portal.evaluate(`document.querySelector("#activity .call button").click(); true`);
    await waitFor(() => portal.evaluate(`document.querySelector("#activity .call")?.textContent.includes("undone") || null`), "undone row");
    const tasksNow = await answer(rpc("tools/call", { name: "sample-api__list_tasks", arguments: {} }));
    const titles = (tasksNow.result.structuredContent?.tasks ?? []).map((t) => t.title);
    check("Undo in the portal reverses the agent's change", titles.includes("Agent task") && !titles.includes("Agent task 2"), titles.join(", "));
    const grants = await portal.evaluate(`document.querySelector("#grants").textContent`);
    check("Remembered decisions are listed with Forget", grants.includes("Always allowed: sample-api__add_task"), grants);
  } finally {
    agent.kill();
  }
  portal.close();
  for (const c of [main2, jobs2]) c.close();
} catch (e) {
  check("smoke test completed", false, e.message);
} finally {
  if (testRecoveryFile) { try { unlinkSync(testRecoveryFile); } catch {} }
  if (hub) {
    try {
      execFileSync("taskkill", ["/F", "/T", "/PID", String(hub.pid)]);
    } catch {
      /* exited */
    }
  }
  stopRuntime();
}

const failed = results.filter((r) => !r.ok).length;
console.log(`\n${results.length - failed}/${results.length} checks passed`);
process.exit(failed ? 1 : 0);
