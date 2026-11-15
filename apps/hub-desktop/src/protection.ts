import { invoke } from "@tauri-apps/api/core";
import { bytes } from "./format";

interface Retired { copies: { id: string; encrypted: boolean; bytes: number }[]; plaintext: number; encrypted: number; bytes: number }
interface Status { supported: boolean; reason?: string; storage?: { generation: string; encrypted: boolean; recovery_available: boolean }; retired?: Retired }
interface Setup { token: string; recovery_key: string; acknowledgment: string }
const el = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const dialog = el<HTMLDialogElement>("protection-dialog");
let appId = "", token = "", generation = "", busy = false;
let retired: Retired | undefined, cleanupScope: "plaintext" | "all" = "plaintext";

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
/** Tell the rest of the Hub window storage changed, so alerts are re-checked at once. */
const changed = () => window.dispatchEvent(new Event("storage-changed"));
const input = (id: string) => el<HTMLInputElement>(id);
const button = (id: string) => el<HTMLButtonElement>(id);

async function request<T>(action: string, payload: object = {}): Promise<T> {
  return invoke<T>("protection_request", { action, payload: { app_id: appId, ...payload } });
}
function step(name: string): void {
  for (const part of ["overview", "setup", "standard", "cleanup", "restore"]) el(`protection-${part}`).hidden = part !== name;
}
function clearSecrets(): void {
  for (const id of ["recovery-code", "recovery-verify", "restore-code"]) input(id).value = "";
  for (const id of ["recovery-saved", "recovery-ack", "standard-ack", "cleanup-ack"]) input(id).checked = false;
  button("recovery-confirm").disabled = true;
  button("standard-confirm").disabled = true;
  button("cleanup-confirm").disabled = true;
}
async function cancelPending(): Promise<void> {
  const pending = token; token = "";
  clearSecrets();
  if (pending) await request("cancel", { token: pending }).catch(() => {});
}
async function run(work: () => Promise<void>): Promise<void> {
  if (busy) return;
  busy = true;
  el("protection-error").textContent = "";
  dialog.setAttribute("aria-busy", "true");
  for (const b of dialog.querySelectorAll<HTMLButtonElement>("button")) b.disabled = true;
  try { await work(); }
  catch (err) { el("protection-error").textContent = String(err); }
  finally {
    busy = false; dialog.removeAttribute("aria-busy");
    for (const b of dialog.querySelectorAll<HTMLButtonElement>("button")) b.disabled = false;
    validate();
  }
}
function validate(): void {
  button("recovery-confirm").disabled = busy || !token || !input("recovery-saved").checked || !input("recovery-ack").checked || input("recovery-verify").value.length < 1;
  button("standard-confirm").disabled = busy || !input("standard-ack").checked;
  button("cleanup-confirm").disabled = busy || !input("cleanup-ack").checked;
}
/** Show which older copies remain, and the buttons to delete them. */
function showRetired(): void {
  const r = retired;
  const total = r ? r.plaintext + r.encrypted : 0;
  el("protection-retired").hidden = total === 0;
  button("cleanup-plaintext").hidden = !r || r.plaintext === 0;
  button("cleanup-all").hidden = !r || r.encrypted === 0;
  if (!r || total === 0) return;
  const parts = [];
  if (r.plaintext) parts.push(`${plural(r.plaintext, "unencrypted copy", "unencrypted copies")}`);
  if (r.encrypted) parts.push(`${plural(r.encrypted, "encrypted copy", "encrypted copies")}`);
  el("protection-retired-text").textContent =
    `Previous copies kept on this PC: ${parts.join(" and ")} (${bytes(r.bytes)}). They were kept when protection changed, so nothing could be lost.` +
    (r.plaintext ? " Unencrypted copies can be read by anyone who obtains the files." : "");
}
function openCleanup(scope: "plaintext" | "all"): void {
  const r = retired;
  if (!r) return;
  cleanupScope = scope;
  clearSecrets();
  const doomed = r.copies.filter((c) => scope === "all" || !c.encrypted);
  const size = doomed.reduce((n, c) => n + c.bytes, 0);
  el("cleanup-summary").textContent =
    `Delete ${plural(doomed.length, "previous copy", "previous copies")} (${bytes(size)}). Your current data is not touched.`;
  el("cleanup-warning").textContent = scope === "all"
    ? "This includes encrypted copies. You will no longer be able to go back to the data as it was before the last protection change, even with your recovery key."
    : "Make sure your current data is complete before you delete the old unencrypted copies. Deleted files cannot be recovered.";
  step("cleanup");
}
async function reload(): Promise<void> {
  await cancelPending(); step("overview");
  const status = await request<Status>("status");
  generation = status.storage?.generation ?? "";
  retired = status.supported ? status.retired : undefined;
  showRetired();
  const enabled = status.supported;
  el("protection-overview").hidden = !enabled;
  el("protection-status").textContent = !enabled ? status.reason ?? "Storage protection is unavailable for this app."
    : status.storage?.encrypted ? `Encrypted storage · ${status.storage.recovery_available ? "recovery configured" : "recovery setup required"}` : "Standard storage · encryption is optional";
}
export function openProtection(id: string, name: string): void {
  if (busy) return;
  appId = id; token = ""; clearSecrets();
  el("protection-title").textContent = `${name} — Storage & recovery`;
  el("protection-status").textContent = "Loading settings…";
  step("none");
  if (!dialog.open) dialog.showModal();
  void run(reload);
}
button("protection-enable").onclick = () => void run(async () => {
  await cancelPending();
  const setup = await request<Setup>("begin");
  token = setup.token;
  input("recovery-code").value = setup.recovery_key;
  el("recovery-ack-text").textContent = setup.acknowledgment;
  step("setup");
});
button("recovery-save").onclick = () => void run(async () => {
  const saved = await invoke<boolean>("save_recovery_key", { recoveryKey: input("recovery-code").value });
  if (saved) input("recovery-saved").checked = true;
});
button("recovery-confirm").onclick = () => void run(async () => {
  const pending = token; token = ""; // A confirmation is consumed once; never retry automatically.
  try {
    await request("enable", { token: pending, recovery_key: input("recovery-verify").value, acknowledged: input("recovery-ack").checked && input("recovery-saved").checked });
    await reload();
    el("protection-status").textContent = "Encryption enabled. Recovery verified. Previous snapshot retained.";
    changed();
  } finally { clearSecrets(); }
});
button("protection-disable").onclick = () => { if (!busy) { clearSecrets(); step("standard"); } };
button("standard-confirm").onclick = () => void run(async () => {
  await request("standard", { expected_generation: generation, acknowledged: input("standard-ack").checked });
  await reload();
  el("protection-status").textContent = "Standard storage is active. Previous encrypted snapshot retained.";
  changed();
});
button("cleanup-plaintext").onclick = () => { if (!busy) openCleanup("plaintext"); };
button("cleanup-all").onclick = () => { if (!busy) openCleanup("all"); };
button("cleanup-confirm").onclick = () => void run(async () => {
  const scope = cleanupScope;
  await request("cleanup", { expected_generation: generation, scope, acknowledged: input("cleanup-ack").checked });
  clearSecrets();
  await reload();
  el("protection-status").textContent = scope === "all" ? "Previous copies deleted." : "Old unencrypted copies deleted.";
  changed();
});
button("protection-recover").onclick = () => { if (!busy) { clearSecrets(); step("restore"); } };
button("restore-confirm").onclick = () => void run(async () => {
  try { await request("recover", { recovery_key: input("restore-code").value }); await reload(); }
  finally { clearSecrets(); }
});
button("protection-reload").onclick = () => void run(reload);
button("protection-close").onclick = () => { if (!busy) { void cancelPending(); dialog.close(); } };
dialog.addEventListener("cancel", (event) => {
  if (busy) event.preventDefault(); else void cancelPending();
});
for (const id of ["recovery-saved", "recovery-ack", "standard-ack", "cleanup-ack", "recovery-verify"]) input(id).addEventListener("input", validate);
