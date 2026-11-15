// The Storage card: how much space Hub apps use, split into database, previous copies,
// files and cache, and how much room is left on the disk. The numbers come from the
// runtime (`storage.usage`); this file only draws them.
import { invoke } from "@tauri-apps/api/core";
import { bytes } from "./format";

interface Row {
  app_id: string;
  name: string | null;
  installed: boolean;
  database: number;
  previous_copies: number;
  files: number;
  cache: number;
  total: number;
}

interface Report {
  apps: Row[];
  totals: { database: number; previous_copies: number; files: number; cache: number; total: number };
  disk: { available: number; total: number; free: number } | null;
  truncated: boolean;
}

const summaryEl = document.querySelector<HTMLElement>("#storage-summary")!;
const diskBar = document.querySelector<HTMLElement>("#storage-disk")!;
const diskLegend = document.querySelector<HTMLElement>("#storage-disk-legend")!;
const partsBar = document.querySelector<HTMLElement>("#storage-parts")!;
const partsLegend = document.querySelector<HTMLElement>("#storage-parts-legend")!;
const bodyEl = document.querySelector<HTMLTableSectionElement>("#storage-rows")!;
const footEl = document.querySelector<HTMLTableSectionElement>("#storage-totals")!;
const noteEl = document.querySelector<HTMLElement>("#storage-note")!;
const stampEl = document.querySelector<HTMLElement>("#storage-stamp")!;
const refreshBtn = document.querySelector<HTMLButtonElement>("#storage-refresh")!;

const PARTS = [
  { key: "database", label: "Database", cls: "database" },
  { key: "previous_copies", label: "Previous copies", cls: "previous" },
  { key: "files", label: "Files", cls: "files" },
  { key: "cache", label: "Cache", cls: "cache" },
] as const;

/** A bar segment sized as a share of `of`. Whatever the segments leave is the track. */
function segment(cls: string, value: number, of: number): HTMLSpanElement {
  const s = document.createElement("span");
  s.className = `seg ${cls}`;
  s.style.width = of > 0 ? `${Math.min((value / of) * 100, 100)}%` : "0";
  // A thin sliver stays visible for anything that is not zero.
  s.style.minWidth = value > 0 ? "3px" : "0";
  return s;
}

function legendItem(cls: string, label: string, value: number): HTMLSpanElement {
  const item = document.createElement("span");
  item.className = "legend-item";
  const swatch = document.createElement("span");
  swatch.className = `swatch ${cls}`;
  swatch.setAttribute("aria-hidden", "true");
  item.append(swatch, `${label} `);
  const strong = document.createElement("strong");
  strong.textContent = bytes(value);
  item.append(strong);
  return item;
}

function cell(text: string, header = false, cls = ""): HTMLTableCellElement {
  const c = document.createElement(header ? "th" : "td");
  if (header) c.scope = "row";
  c.textContent = text;
  if (cls) c.className = cls;
  return c;
}

function render(r: Report): void {
  const t = r.totals;
  summaryEl.textContent = r.disk
    ? `Hub apps use ${bytes(t.total)}. ${bytes(r.disk.available)} free of ${bytes(r.disk.total)} on this disk.`
    : `Hub apps use ${bytes(t.total)}.`;

  // Disk: Hub apps, everything else that is used, and what is left.
  diskBar.replaceChildren();
  diskLegend.replaceChildren();
  diskBar.hidden = diskLegend.hidden = !r.disk;
  if (r.disk) {
    const used = Math.max(r.disk.total - r.disk.available, 0);
    const other = Math.max(used - t.total, 0);
    diskBar.append(segment("apps", t.total, r.disk.total), segment("other", other, r.disk.total));
    diskBar.setAttribute(
      "aria-label",
      `Disk: Hub apps ${bytes(t.total)}, other files ${bytes(other)}, free ${bytes(r.disk.available)}`,
    );
    diskLegend.append(
      legendItem("apps", "Hub apps", t.total),
      legendItem("other", "Everything else", other),
      legendItem("free", "Free", r.disk.available),
    );
  }

  // What the apps' space is made of.
  partsBar.replaceChildren(...PARTS.map((p) => segment(p.cls, t[p.key], t.total)));
  partsBar.setAttribute("aria-label", PARTS.map((p) => `${p.label} ${bytes(t[p.key])}`).join(", "));
  partsLegend.replaceChildren(...PARTS.map((p) => legendItem(p.cls, p.label, t[p.key])));

  const rows = [...r.apps].sort((a, b) => b.total - a.total || (a.name ?? a.app_id).localeCompare(b.name ?? b.app_id));
  bodyEl.replaceChildren(
    ...rows.map((a) => {
      const tr = document.createElement("tr");
      tr.dataset.appId = a.app_id;
      const label = a.installed ? (a.name ?? a.app_id) : `${a.app_id} (not installed)`;
      tr.append(cell(label, true), cell(bytes(a.database), false, "num"), cell(bytes(a.previous_copies), false, "num"), cell(bytes(a.files), false, "num"), cell(bytes(a.cache), false, "num"), cell(bytes(a.total), false, "num total"));
      return tr;
    }),
  );
  const foot = document.createElement("tr");
  foot.append(cell("All apps", true), cell(bytes(t.database), false, "num"), cell(bytes(t.previous_copies), false, "num"), cell(bytes(t.files), false, "num"), cell(bytes(t.cache), false, "num"), cell(bytes(t.total), false, "num total"));
  footEl.replaceChildren(foot);

  noteEl.textContent = r.truncated
    ? "Some app folders hold so many files that the sizes shown are a lower bound."
    : "";
  stampEl.textContent = `Updated ${new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}`;
}

/** Measure and redraw. `fresh` skips the runtime's short cache. */
export async function refreshStorage(fresh = false): Promise<void> {
  refreshBtn.disabled = true;
  try {
    render(await invoke<Report>("storage_usage", { fresh }));
  } catch (err) {
    summaryEl.textContent = `Could not measure storage: ${String(err)}`;
  } finally {
    refreshBtn.disabled = false;
  }
}

export function initStorage(): void {
  refreshBtn.addEventListener("click", () => void refreshStorage(true));
  // Deleting copies or changing protection changes the numbers at once.
  window.addEventListener("storage-changed", () => void refreshStorage(true));
  window.addEventListener("focus", () => void refreshStorage());
  setInterval(() => {
    if (document.visibilityState === "visible") void refreshStorage();
  }, 60_000);
  void refreshStorage();
}
