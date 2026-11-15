// The notification bell: alerts that need the user's attention, such as a leftover
// unencrypted copy of their data, an unreachable runtime, or an app that failed to open.
// The list lives in the Hub's native side (src-tauri/src/notifications.rs); this file
// only shows it. Alerts with the same key are one alert, and a cleared condition removes
// its alert, so the list reflects what is true now.
import { invoke } from "@tauri-apps/api/core";

interface Action {
  kind: string;
  label: string;
  app_id: string;
  app_name: string;
}

interface Item {
  id: number;
  key: string;
  level: "info" | "warning" | "error";
  title: string;
  body: string;
  created_at: number;
  read: boolean;
  action?: Action;
}

interface Snapshot {
  items: Item[];
  unread: number;
}

const bell = document.querySelector<HTMLButtonElement>("#notif-bell")!;
const countEl = document.querySelector<HTMLElement>("#notif-count")!;
const panel = document.querySelector<HTMLElement>("#notif-panel")!;
const listEl = document.querySelector<HTMLUListElement>("#notif-list")!;
const emptyEl = document.querySelector<HTMLElement>("#notif-empty")!;
const readBtn = document.querySelector<HTMLButtonElement>("#notif-read")!;
const clearBtn = document.querySelector<HTMLButtonElement>("#notif-clear")!;

let current: Snapshot = { items: [], unread: 0 };
let openStorage: (appId: string, appName: string) => void = () => {};

function when(ms: number): string {
  return new Date(ms).toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}

function renderBadge(unread: number): void {
  countEl.hidden = unread === 0;
  countEl.textContent = unread > 9 ? "9+" : String(unread);
  bell.setAttribute("aria-label", unread ? `Notifications, ${unread} unread` : "Notifications");
  bell.title = bell.getAttribute("aria-label")!;
}

function renderList(items: Item[]): void {
  emptyEl.hidden = items.length > 0;
  readBtn.disabled = clearBtn.disabled = items.length === 0;
  listEl.replaceChildren(
    ...items.map((n) => {
      const li = document.createElement("li");
      li.className = `notif ${n.level}${n.read ? "" : " unread"}`;
      const text = document.createElement("div");
      text.className = "notif-text";
      const title = document.createElement("strong");
      title.textContent = n.title;
      const body = document.createElement("p");
      body.textContent = n.body;
      const time = document.createElement("small");
      time.textContent = when(n.created_at);
      text.append(title, body, time);
      const row = document.createElement("div");
      row.className = "notif-row";
      if (n.action?.kind === "storage") {
        const go = document.createElement("button");
        go.type = "button";
        go.className = "small primary";
        go.textContent = n.action.label;
        go.addEventListener("click", () => {
          setOpen(false);
          openStorage(n.action!.app_id, n.action!.app_name);
        });
        row.append(go);
      }
      const dismiss = document.createElement("button");
      dismiss.type = "button";
      dismiss.className = "small";
      dismiss.textContent = "Dismiss";
      dismiss.setAttribute("aria-label", `Dismiss: ${n.title}`);
      dismiss.addEventListener("click", () => void apply(invoke<Snapshot>("notifications_dismiss", { id: n.id }), true));
      row.append(dismiss);
      li.append(text, row);
      return li;
    }),
  );
}

/** Show a snapshot. `keepNew` leaves unread styling in place while the panel is open. */
function render(s: Snapshot): void {
  current = s;
  renderBadge(s.unread);
  renderList(s.items);
}

// Requests overlap (the background check, "mark all read", a dismiss), and their answers
// can arrive out of order. An answer older than one already shown would put stale state
// back, such as an unread badge right after the user read everything, so it is dropped.
let startedCount = 0;
let shownCount = 0;

async function apply(work: Promise<Snapshot>, whileOpen = false): Promise<void> {
  const mine = ++startedCount;
  try {
    const s = await work;
    if (mine < shownCount) return;
    shownCount = mine;
    if (whileOpen) {
      // Keep items the user is looking at from changing under them, apart from removals.
      current = s;
      renderBadge(s.unread);
      renderList(s.items.map((n) => ({ ...n, read: n.read && !pendingNew.has(n.id) })));
    } else {
      render(s);
    }
  } catch {
    /* alerts are a convenience; a failure here must not disturb the Hub */
  }
}

// Alerts that were unread when the panel opened, so they stay highlighted while it is open.
let pendingNew = new Set<number>();

function setOpen(open: boolean): void {
  panel.hidden = !open;
  bell.setAttribute("aria-expanded", String(open));
  if (open) {
    pendingNew = new Set(current.items.filter((n) => !n.read).map((n) => n.id));
    renderList(current.items);
    void apply(invoke<Snapshot>("notifications_read_all"), true);
  } else {
    pendingNew = new Set();
    renderList(current.items);
  }
}

/** Re-check what needs attention (old unencrypted copies) and update the list. */
export async function refreshAlerts(): Promise<void> {
  try {
    await apply(invoke<Snapshot>("refresh_alerts"), !panel.hidden);
  } catch {
    await apply(invoke<Snapshot>("notifications_list"), !panel.hidden);
  }
}

/** Raise an alert for something that went wrong. Same key: one alert, updated. */
export async function report(key: string, level: "info" | "warning" | "error", title: string, body: string): Promise<void> {
  await apply(invoke<Snapshot>("notifications_push", { key, level, title, body }), !panel.hidden);
}

/** The condition behind an alert has cleared. */
export async function resolve(key: string): Promise<void> {
  await apply(invoke<Snapshot>("notifications_resolve", { key }), !panel.hidden);
}

export function initNotifications(onReview: (appId: string, appName: string) => void): void {
  openStorage = onReview;
  bell.addEventListener("click", () => setOpen(panel.hidden));
  readBtn.addEventListener("click", () => void apply(invoke<Snapshot>("notifications_read_all"), true));
  clearBtn.addEventListener("click", () => {
    pendingNew = new Set();
    void apply(invoke<Snapshot>("notifications_clear"));
  });
  document.addEventListener("click", (e) => {
    if (!panel.hidden && !panel.contains(e.target as Node) && !bell.contains(e.target as Node)) setOpen(false);
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !panel.hidden) {
      setOpen(false);
      bell.focus();
    }
  });
  // Storage screens announce a change, so a cleared condition clears its alert at once.
  window.addEventListener("storage-changed", () => void refreshAlerts());
  window.addEventListener("focus", () => void refreshAlerts());
  setInterval(() => {
    if (document.visibilityState === "visible") void refreshAlerts();
  }, 60_000);
  renderBadge(0);
  void refreshAlerts();
}
