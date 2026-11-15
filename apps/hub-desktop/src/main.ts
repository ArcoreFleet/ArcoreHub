import { invoke } from "@tauri-apps/api/core";
import { openProtection } from "./protection";
import { initNotifications, report, resolve } from "./notifications";
import { initStorage } from "./storage";
import { initTheme } from "./theme";

interface RuntimeStatus {
  build: string;
  channel: string;
  protocol: number;
  pid: number;
  uptime_secs: number;
  clients: number;
}

interface Spoke {
  app_id: string;
  name: string;
  description: string;
}

const runtimeEl = document.querySelector<HTMLDivElement>("#runtime")!;
const spokesEl = document.querySelector<HTMLUListElement>("#spokes")!;
const noticeEl = document.querySelector<HTMLParagraphElement>("#notice")!;
const emptyEl = document.querySelector<HTMLParagraphElement>("#empty")!;
const countEl = document.querySelector<HTMLParagraphElement>("#apps-count")!;

initTheme(document.querySelector<HTMLButtonElement>("#theme-toggle"), true);
initNotifications((appId, appName) => openProtection(appId, appName));
initStorage();

/** Up to two initials for an app's tile, e.g. "Sample Notes" -> "SN". */
function initials(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const letters = words.length > 1 ? words[0][0] + words[1][0] : name.trim().slice(0, 2);
  return letters.toUpperCase();
}

function showNotice(text: string): void {
  noticeEl.textContent = text;
  noticeEl.hidden = false;
}

function renderSpokes(spokes: Spoke[], preferences: Record<string, string>): void {
  emptyEl.hidden = spokes.length > 0;
  countEl.textContent = spokes.length ? `${spokes.length} installed` : "";
  spokesEl.replaceChildren(
    ...spokes.map((s) => {
      const li = document.createElement("li");
      li.className = "card";
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "spoke";
      const mono = document.createElement("span");
      mono.className = "mono";
      mono.setAttribute("aria-hidden", "true");
      mono.textContent = initials(s.name);
      const text = document.createElement("span");
      text.className = "spoke-text";
      const title = document.createElement("strong");
      title.textContent = s.name;
      const desc = document.createElement("span");
      desc.className = "desc";
      desc.textContent = s.description;
      text.append(title, desc);
      btn.append(mono, text);
      btn.addEventListener("click", () => {
        noticeEl.hidden = true;
        const key = `open-failed:${s.app_id}`;
        invoke("open_spoke", { appId: s.app_id }).then(
          () => void resolve(key),
          (err) => {
            showNotice(String(err));
            void report(key, "error", `Could not open ${s.name}`, String(err));
          },
        );
      });
      li.append(btn);
      const foot = document.createElement("div");
      foot.className = "card-foot";
      const label = document.createElement("label");
      label.textContent = "Update channel ";
      const select = document.createElement("select");
      select.setAttribute("aria-label", `Update channel for ${s.name}`);
      for (const channel of ["stable", "preview", "beta"]) {
        const option = document.createElement("option");
        option.value = channel;
        option.textContent = channel[0].toUpperCase() + channel.slice(1);
        select.append(option);
      }
      select.value = preferences[s.app_id] ?? "stable";
      select.addEventListener("change", async () => {
        select.disabled = true;
        try {
          await invoke("set_release_channel", { appId: s.app_id, channel: select.value });
          preferences[s.app_id] = select.value;
          showNotice(`Channel saved for ${s.name}. Your installed version is unchanged; channel downloads are not available yet.`);
        } catch (err) {
          select.value = preferences[s.app_id] ?? "stable";
          showNotice(String(err));
        } finally { select.disabled = false; }
      });
      label.append(select);
      foot.append(label);
      const protection = document.createElement("button");
      protection.type = "button";
      protection.className = "protection-button";
      protection.textContent = "Storage & recovery";
      protection.setAttribute("aria-label", `Storage and recovery for ${s.name}`);
      protection.addEventListener("click", () => openProtection(s.app_id, s.name));
      foot.append(protection);
      li.append(foot);
      return li;
    }),
  );
}

async function refresh(): Promise<void> {
  try {
    const status = await invoke<RuntimeStatus>("runtime_status");
    runtimeEl.textContent = status.channel === "prod" ? "Runtime connected" : `Runtime connected · ${status.channel}`;
    runtimeEl.title = `${status.build} · pid ${status.pid} · protocol ${status.protocol}`;
    runtimeEl.className = "runtime ok";
    renderSpokes(await invoke<Spoke[]>("list_spokes"), await invoke<Record<string, string>>("release_preferences"));
    void resolve("runtime-unavailable");
  } catch (err) {
    runtimeEl.textContent = "Runtime unavailable";
    runtimeEl.className = "runtime bad";
    showNotice(String(err));
    void report("runtime-unavailable", "error", "ArcoreHub cannot reach its runtime", String(err));
  }
}

document.querySelector<HTMLButtonElement>("#portal")!.addEventListener("click", () => {
  invoke("show_portal").catch((err) => showNotice(String(err)));
});

void invoke<{ shortcut: string | null }>("portal_status")
  .then((s) => {
    const kbd = document.querySelector<HTMLElement>("#portal kbd")!;
    if (s.shortcut) kbd.textContent = s.shortcut;
    else kbd.remove();
  })
  .catch(() => {});

void refresh();
