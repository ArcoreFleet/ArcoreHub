// Shared helpers for driving ArcoreHub's WebView2 windows over the Chrome DevTools
// Protocol (Node 24 built-in WebSocket, no dependencies). Used by this repository's
// smoke test and by spoke repositories' own Hub tests.

import { existsSync, readFileSync, writeFileSync, mkdirSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";

export const WEBVIEW_DEBUG_ENV = { WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=0" };

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

export async function waitFor(fn, what, timeoutMs = 20000) {
  const start = Date.now();
  for (;;) {
    try {
      const v = await fn();
      if (v) return v;
    } catch {
      /* retry */
    }
    if (Date.now() - start > timeoutMs) throw new Error(`timed out waiting for ${what}`);
    await sleep(200);
  }
}

export function findFile(root, name, newerThan) {
  if (!existsSync(root)) return null;
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    const p = join(root, entry.name);
    if (entry.isDirectory()) {
      const f = findFile(p, name, newerThan);
      if (f) return f;
    } else if (entry.name === name && statSync(p).mtimeMs >= newerThan) {
      return p;
    }
  }
  return null;
}

export async function devtoolsPort(root, since) {
  const file = await waitFor(() => findFile(root, "DevToolsActivePort", since), `DevToolsActivePort under ${root}`);
  return Number(readFileSync(file, "utf8").split(/\r?\n/)[0]);
}

export async function connectPage(port, urlPrefix, shotsDir = null) {
  const target = await waitFor(async () => {
    const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    const matches = typeof urlPrefix === "function" ? urlPrefix : (url) => url.startsWith(urlPrefix);
    return list.find((t) => t.type === "page" && matches(t.url));
  }, `page ${urlPrefix} on port ${port}`);
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((res, rej) => {
    ws.onopen = res;
    ws.onerror = rej;
  });
  let id = 0;
  const pending = new Map();
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.id && pending.has(m.id)) {
      pending.get(m.id)(m);
      pending.delete(m.id);
    }
  };
  const send = (method, params = {}) =>
    new Promise((res) => {
      const i = ++id;
      pending.set(i, res);
      ws.send(JSON.stringify({ id: i, method, params }));
    });
  const evaluate = async (expression) => {
    const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (r.error) throw new Error(r.error.message);
    if (r.result.exceptionDetails) {
      throw new Error(r.result.exceptionDetails.exception?.description ?? r.result.exceptionDetails.text);
    }
    return r.result.result.value;
  };
  const screenshot = async (name) => {
    if (!shotsDir) return;
    mkdirSync(shotsDir, { recursive: true });
    const r = await send("Page.captureScreenshot", { format: "png" });
    writeFileSync(join(shotsDir, `${name}.png`), Buffer.from(r.result.data, "base64"));
  };
  return { evaluate, screenshot, url: target.url, close: () => ws.close() };
}

