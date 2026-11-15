// Dark and light themes for the Hub's own windows. Dark is the default; the choice is
// kept in this WebView's local storage and shared by the Hub window and the portal,
// which are the same origin. public/theme-init.js applies it before first paint.
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";

export type Theme = "dark" | "light";

const KEY = "arcore.theme";

function saved(): Theme {
  try {
    return localStorage.getItem(KEY) === "light" ? "light" : "dark";
  } catch {
    return "dark";
  }
}

function apply(theme: Theme, toggle: HTMLButtonElement | null, titleBar: boolean): void {
  document.documentElement.dataset.theme = theme;
  if (toggle) {
    const next = theme === "dark" ? "light" : "dark";
    toggle.setAttribute("aria-label", `Switch to ${next} theme`);
    toggle.title = `Switch to ${next} theme`;
  }
  // Match the native title bar. Cosmetic, so a refusal is ignored.
  if (titleBar) void getCurrentWindow().setTheme(theme).catch(() => {});
}

/**
 * Apply the saved theme and keep it in step with the other Hub window. Pass the
 * toggle button in the window that has one; `titleBar` is for decorated windows.
 */
export function initTheme(toggle: HTMLButtonElement | null, titleBar: boolean): void {
  apply(saved(), toggle, titleBar);
  void invoke("hub_theme", { choice: saved() }).catch(console.error);
  toggle?.addEventListener("click", () => {
    const next: Theme = document.documentElement.dataset.theme === "light" ? "dark" : "light";
    try {
      localStorage.setItem(KEY, next);
    } catch {
      /* not persisted; still applies to this window */
    }
    apply(next, toggle, titleBar);
    void invoke("hub_theme", { choice: next }).catch(console.error);
  });
  window.addEventListener("arcore-theme-changed", (event) => {
    const theme = (event as CustomEvent).detail?.master;
    if (theme !== "dark" && theme !== "light") return;
    try { localStorage.setItem(KEY, theme); } catch { /* unavailable storage */ }
    apply(theme, toggle, titleBar);
  });
  // Fired in the other Hub window when one of them changes the theme.
  window.addEventListener("storage", (e) => {
    if (e.key === KEY) apply(saved(), toggle, titleBar);
  });
}
