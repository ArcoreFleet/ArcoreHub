// The portal: switch between apps, open several at once, and keep groups (PRT-01..03).
import { invoke } from "@tauri-apps/api/core";
import { initTheme } from "./theme";

interface AppState {
  app_id: string;
  name: string;
  description: string;
  open: boolean;
  service_running: boolean;
  active_jobs: number;
}

interface Group {
  name: string;
  app_ids: string[];
}

const $ = <T extends HTMLElement>(sel: string) => document.querySelector<T>(sel)!;
const searchEl = $<HTMLInputElement>("#search");
const appsEl = $<HTMLUListElement>("#apps");
const groupsEl = $<HTMLUListElement>("#groups");
const noticeEl = $<HTMLParagraphElement>("#notice");
const openSelectedBtn = $<HTMLButtonElement>("#open-selected");
const groupNameEl = $<HTMLInputElement>("#group-name");
const saveGroupBtn = $<HTMLButtonElement>("#save-group");
const shortcutEl = $<HTMLElement>("#shortcut");

// The portal follows the theme chosen in the Hub window.
initTheme(null, false);

let apps: AppState[] = [];
let groups: Group[] = [];
const selected = new Set<string>();
let active = 0;

function notice(text: string, isError = false): void {
  noticeEl.textContent = text;
  noticeEl.className = isError ? "notice error" : "notice";
  noticeEl.hidden = !text;
}

function visible(): AppState[] {
  const q = searchEl.value.trim().toLowerCase();
  return q ? apps.filter((a) => a.name.toLowerCase().includes(q) || a.description.toLowerCase().includes(q)) : apps;
}

function badge(text: string, cls: string): HTMLSpanElement {
  const b = document.createElement("span");
  b.className = `badge ${cls}`;
  b.textContent = text;
  return b;
}

function renderApps(): void {
  const list = visible();
  active = Math.min(active, Math.max(list.length - 1, 0));
  appsEl.replaceChildren(
    ...list.map((a, i) => {
      const li = document.createElement("li");
      li.className = `app${i === active ? " active" : ""}`;
      li.dataset.appId = a.app_id;
      li.setAttribute("role", "option");
      li.setAttribute("aria-selected", String(selected.has(a.app_id)));
      const box = document.createElement("input");
      box.type = "checkbox";
      box.checked = selected.has(a.app_id);
      box.setAttribute("aria-label", `Select ${a.name}`);
      box.addEventListener("click", (e) => {
        e.stopPropagation();
        toggle(a.app_id);
      });
      const text = document.createElement("div");
      const name = document.createElement("span");
      name.className = "name";
      name.textContent = a.name;
      const desc = document.createElement("span");
      desc.className = "desc";
      desc.textContent = a.description;
      text.append(name, desc);
      const meta = document.createElement("div");
      meta.className = "meta";
      if (a.open) meta.append(badge("Open", "open"));
      if (a.service_running) meta.append(badge("Backend", ""));
      if (a.active_jobs > 0) meta.append(badge(`${a.active_jobs} job${a.active_jobs > 1 ? "s" : ""}`, "busy"));
      if (a.open) {
        const close = document.createElement("button");
        close.type = "button";
        close.className = "small";
        close.textContent = "Close";
        close.setAttribute("aria-label", `Close ${a.name}`);
        close.addEventListener("click", (e) => {
          e.stopPropagation();
          void run(() => invoke("close_spoke", { appId: a.app_id }));
        });
        meta.append(close);
      }
      li.append(box, text, meta);
      li.addEventListener("click", () => void openApps([a.app_id]));
      return li;
    }),
  );
  if (!list.length) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = apps.length ? "No apps match." : "No apps installed.";
    appsEl.append(li);
  }
  openSelectedBtn.disabled = selected.size === 0;
  openSelectedBtn.textContent = selected.size > 1 ? `Open ${selected.size} apps` : "Open selected";
  saveGroupBtn.disabled = selected.size === 0 || !groupNameEl.value.trim();
}

function renderGroups(): void {
  const names = new Map(apps.map((a) => [a.app_id, a.name]));
  groupsEl.replaceChildren(
    ...groups.map((g) => {
      const li = document.createElement("li");
      li.className = "group";
      li.dataset.group = g.name;
      const label = document.createElement("strong");
      label.textContent = g.name;
      const inside = document.createElement("span");
      inside.className = "apps-in";
      inside.textContent = g.app_ids.map((id) => names.get(id) ?? id).join(", ");
      const row = document.createElement("div");
      row.className = "row";
      const open = document.createElement("button");
      open.type = "button";
      open.className = "small";
      open.textContent = "Open";
      open.setAttribute("aria-label", `Open group ${g.name}`);
      open.addEventListener("click", () => void openApps(g.app_ids));
      const del = document.createElement("button");
      del.type = "button";
      del.className = "small";
      del.textContent = "Delete";
      del.setAttribute("aria-label", `Delete group ${g.name}`);
      del.addEventListener("click", () => void run(() => invoke("delete_group", { name: g.name })));
      row.append(open, del);
      li.append(label, inside, row);
      return li;
    }),
  );
  if (!groups.length) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = "Select apps and save them as a group to open them together.";
    groupsEl.append(li);
  }
}

function toggle(id: string): void {
  if (selected.has(id)) selected.delete(id);
  else selected.add(id);
  renderApps();
}

async function refresh(): Promise<void> {
  try {
    apps = await invoke<AppState[]>("hub_state");
    groups = await invoke<Group[]>("list_groups");
    for (const id of [...selected]) if (!apps.some((a) => a.app_id === id)) selected.delete(id);
    renderApps();
    renderGroups();
  } catch (e) {
    notice(String(e), true);
  }
}

async function run(action: () => Promise<unknown>): Promise<void> {
  try {
    notice("");
    await action();
  } catch (e) {
    notice(String(e), true);
  }
  await refresh();
}

async function openApps(ids: string[]): Promise<void> {
  if (!ids.length) return;
  // Clear first, so a selection made while the apps open is kept.
  selected.clear();
  renderApps();
  await run(() => invoke("open_spokes", { appIds: ids }));
}

openSelectedBtn.addEventListener("click", () => void openApps([...selected]));
saveGroupBtn.addEventListener("click", () =>
  void run(async () => {
    await invoke("save_group", { name: groupNameEl.value, appIds: [...selected] });
    groupNameEl.value = "";
  }),
);
groupNameEl.addEventListener("input", renderApps);
searchEl.addEventListener("input", () => {
  active = 0;
  renderApps();
});

document.addEventListener("keydown", (e) => {
  const list = visible();
  if (e.key === "Escape") {
    void invoke("hide_portal");
  } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    active = Math.max(0, Math.min(list.length - 1, active + (e.key === "ArrowDown" ? 1 : -1)));
    renderApps();
  } else if (e.key === "Enter" && document.activeElement !== groupNameEl) {
    e.preventDefault();
    void openApps(selected.size ? [...selected] : list[active] ? [list[active].app_id] : []);
  } else if (e.key === " " && document.activeElement === searchEl && !searchEl.value && list[active]) {
    e.preventDefault();
    toggle(list[active].app_id);
  }
});

window.addEventListener("portal-shown", () => {
  searchEl.value = "";
  searchEl.focus();
  void refresh();
});
window.addEventListener("focus", () => void refresh());
setInterval(() => {
  if (document.visibilityState === "visible") void refresh();
}, 3000);

void (async () => {
  try {
    const s = await invoke<{ shortcut: string | null; registered: boolean; error: string | null }>("portal_status");
    shortcutEl.textContent = s.shortcut ?? "No shortcut";
    if (!s.registered) {
      shortcutEl.classList.add("off");
      notice(s.error ?? "The portal shortcut is unavailable.", true);
    }
  } catch {
    /* status is informational */
  }
  searchEl.focus();
  await refresh();
})();
