//! The spoke SDK served at `/__arcore/sdk.js` in every spoke window.
//!
//! It exposes a frozen `window.Arcore` object. The SDK carries no identity: the Hub
//! derives the caller from the window it was served into.

pub const PATH: &str = "/__arcore/sdk.js";

pub const SOURCE: &str = r#"// ArcoreHub spoke SDK v1
(() => {
  "use strict";
  const internals = window.__TAURI_INTERNALS__;
  if (!internals || typeof internals.invoke !== "function") {
    throw new Error("ArcoreHub SDK: not running inside an ArcoreHub spoke window");
  }
  const call = (op, args) => internals.invoke("spoke_call", { op, args });
  let themeState = window.__ARCORE_THEME__ || {master:"dark", preference:"hub", resolved:"dark"};
  const themeListeners = new Set();
  const applyTheme = (state) => {
    themeState = Object.freeze({...state});
    document.documentElement.dataset.theme = state.resolved;
    document.documentElement.style.colorScheme = state.resolved;
    themeListeners.forEach(fn => fn(themeState));
    return themeState;
  };
  window.addEventListener("arcore-theme-changed", event => applyTheme(event.detail));
  const theme = Object.freeze({
    get: () => call("theme.get", {}).then(applyTheme),
    set: preference => call("theme.set", {preference}).then(applyTheme),
    subscribe: listener => {themeListeners.add(listener); listener(themeState); return () => themeListeners.delete(listener);}
  });
  applyTheme(themeState);
  void theme.get().catch(console.error);
  const storage = Object.freeze({
    query: (sql, params = []) => call("storage.query", { sql, params }),
    execute: (sql, params = []) => call("storage.execute", { sql, params }),
  });
  const jobs = Object.freeze({
    submit: (jobType, params = {}, idempotencyKey) =>
      call("jobs.submit", idempotencyKey === undefined
        ? { job_type: jobType, params }
        : { job_type: jobType, params, idempotency_key: idempotencyKey }),
    get: (id) => call("jobs.get", { id }),
    list: () => call("jobs.list", {}),
    cancel: (id) => call("jobs.cancel", { id }),
  });
  Object.defineProperty(window, "Arcore", {
    value: Object.freeze({ version: 1, storage, jobs, theme }),
    writable: false,
    configurable: false,
  });
})();
"#;
