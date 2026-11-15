// Server card: which authority this Hub is enrolled with, and profile import.
import { invoke } from "@tauri-apps/api/core";

interface Status {
  enrolled: boolean;
  environment: string;
  authority_id?: string;
  tenant?: string;
  version?: number;
  expires?: number;
  endpoints?: string[];
  valid?: boolean;
  problem?: string | null;
  refreshed_at?: number | null;
}

interface Preview {
  authority_id: string;
  environment: string;
  tenant: string;
  version: number;
  expires: number;
  endpoints: string[];
  replaces: string | null;
}

const $ = <T extends HTMLElement>(sel: string) => document.querySelector<T>(sel)!;
const statusEl = $<HTMLParagraphElement>("#server-status");
const detailEl = $<HTMLParagraphElement>("#server-detail");
const checkEl = $<HTMLParagraphElement>("#server-check");
const fileEl = $<HTMLInputElement>("#server-file");
const dialog = $<HTMLDialogElement>("#server-dialog");
const confirmText = $<HTMLParagraphElement>("#server-confirm-text");
const confirmWarn = $<HTMLParagraphElement>("#server-confirm-warn");
const confirmBtn = $<HTMLButtonElement>("#server-confirm");
const actionBtns = ["#server-check-btn", "#server-refresh", "#server-remove"].map((s) => $<HTMLButtonElement>(s));

let pending: { profile: string; replace: boolean } | null = null;

const date = (secs?: number | null) => (secs ? new Date(secs * 1000).toLocaleString() : "never");

function say(el: HTMLElement, text: string, cls = ""): void {
  el.textContent = text;
  el.className = cls;
}

async function refreshStatus(): Promise<void> {
  try {
    const s = await invoke<Status>("authority_status");
    actionBtns.forEach((b) => (b.disabled = !s.enrolled));
    if (!s.enrolled) {
      say(statusEl, "Not enrolled with a server yet.");
      say(detailEl, `Download your ArcoreHub profile from the Arcore Portal, then import it here. This ${s.environment === "dev" ? "development" : "production"} build accepts only ${s.environment} profiles.`);
      return;
    }
    say(statusEl, `${s.authority_id} · ${s.tenant ?? ""} · ${s.environment} · configuration v${s.version}`, s.valid ? "ok" : "bad");
    say(
      detailEl,
      s.valid
        ? `Endpoints: ${(s.endpoints ?? []).join(", ")}. Valid until ${date(s.expires)}. Last refreshed: ${date(s.refreshed_at)}.`
        : `The stored configuration is not valid: ${s.problem}. Refresh it, or import a new profile.`,
    );
  } catch (e) {
    say(statusEl, String(e), "bad");
  }
}

async function preview(profile: string): Promise<void> {
  try {
    const p = await invoke<Preview>("authority_preview", { profile });
    pending = { profile, replace: Boolean(p.replaces) };
    confirmText.textContent = `Enroll this ArcoreHub with ${p.authority_id} (${p.tenant}, ${p.environment}), configuration v${p.version}, reached at ${p.endpoints.join(", ")}?`;
    confirmWarn.textContent = p.replaces
      ? `This replaces your enrollment with ${p.replaces}. Apps and data from that server will not carry over automatically.`
      : "";
    confirmWarn.hidden = !p.replaces;
    confirmBtn.textContent = p.replaces ? `Replace ${p.replaces}` : "Enroll";
    dialog.showModal();
  } catch (e) {
    say(checkEl, `This profile was refused: ${e}`, "bad");
  }
}

fileEl.addEventListener("change", async () => {
  const file = fileEl.files?.[0];
  fileEl.value = "";
  if (!file) return;
  if (file.size > 64 * 1024) return say(checkEl, "That file is too large to be an ArcoreHub profile.", "bad");
  await preview(await file.text());
});

$("#server-import").addEventListener("click", () => fileEl.click());
$("#server-cancel").addEventListener("click", () => {
  pending = null;
  dialog.close();
});
confirmBtn.addEventListener("click", async () => {
  if (!pending) return;
  try {
    const r = await invoke<Preview>("authority_import", pending);
    say(checkEl, `Enrolled with ${r.authority_id}.`, "ok");
  } catch (e) {
    say(checkEl, String(e), "bad");
  }
  pending = null;
  dialog.close();
  await refreshStatus();
});

actionBtns[0].addEventListener("click", async () => {
  say(checkEl, "Checking…");
  try {
    const r = await invoke<{ reachable: boolean; endpoint?: string; millis?: number; errors?: { endpoint: string; error: string }[] }>("authority_check");
    if (r.reachable) say(checkEl, `Reached ${r.endpoint} over pinned TLS in ${r.millis} ms.`, "ok");
    else say(checkEl, `Unreachable: ${(r.errors ?? []).map((e) => `${e.endpoint}: ${e.error}`).join("; ")}`, "bad");
  } catch (e) {
    say(checkEl, String(e), "bad");
  }
});
actionBtns[1].addEventListener("click", async () => {
  say(checkEl, "Refreshing…");
  try {
    const r = await invoke<{ version: number; updated: boolean; from: string }>("authority_refresh");
    say(checkEl, r.updated ? `Updated to configuration v${r.version} from ${r.from}.` : `Already current (v${r.version}).`, "ok");
  } catch (e) {
    say(checkEl, String(e), "bad");
  }
  await refreshStatus();
});
actionBtns[2].addEventListener("click", async () => {
  if (!confirm("Remove this server? ArcoreHub stops trusting it until you import a profile again.")) return;
  try {
    await invoke("authority_remove");
    say(checkEl, "Removed.");
  } catch (e) {
    say(checkEl, String(e), "bad");
  }
  await refreshStatus();
});

void (async () => {
  await refreshStatus();
  const opened = await invoke<string | null>("pending_profile").catch(() => null);
  if (opened) await preview(opened);
})();
