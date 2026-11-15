// Portal "Agents" tab: approve MCP tool calls, review the activity log, undo
// reversible changes, and manage remembered decisions (MCP-04..06).
import { invoke } from "@tauri-apps/api/core";

interface Request {
  id: number;
  client: string;
  app: string;
  tool: string;
  description: string;
  reversal: "none" | "undo" | "snapshot";
  can_remember: boolean;
  arguments: unknown;
}

interface Call {
  id: number;
  at: number;
  client: string;
  tool: string;
  effect: string;
  approval: string;
  outcome: string;
  can_undo: boolean;
  undone_at: number | null;
}

interface Grant {
  tool: string;
  decision: "allow" | "deny";
}

const $ = <T extends HTMLElement>(sel: string) => document.querySelector<T>(sel)!;
const appsTab = $<HTMLDivElement>("#tab-apps");
const agentsTab = $<HTMLDivElement>("#tab-agents");
const appsBtn = $<HTMLButtonElement>("#tab-apps-btn");
const agentsBtn = $<HTMLButtonElement>("#tab-agents-btn");
const badge = $<HTMLSpanElement>("#agent-badge");
const requestsEl = $<HTMLUListElement>("#requests");
const activityEl = $<HTMLUListElement>("#activity");
const grantsEl = $<HTMLUListElement>("#grants");
const noticeEl = $<HTMLParagraphElement>("#notice");

function notice(text: string, isError = false): void {
  noticeEl.textContent = text;
  noticeEl.className = isError ? "notice error" : "notice";
  noticeEl.hidden = !text;
}

function show(tab: "apps" | "agents"): void {
  const agents = tab === "agents";
  appsTab.hidden = agents;
  agentsTab.hidden = !agents;
  appsBtn.setAttribute("aria-selected", String(!agents));
  agentsBtn.setAttribute("aria-selected", String(agents));
  if (agents) void refresh();
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls = "", text = ""): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text) e.textContent = text;
  return e;
}

function button(text: string, cls: string, label: string, onClick: () => Promise<unknown>): HTMLButtonElement {
  const b = el("button", cls, text);
  b.type = "button";
  b.setAttribute("aria-label", label);
  b.addEventListener("click", () => void act(onClick));
  return b;
}

async function act(action: () => Promise<unknown>): Promise<void> {
  try {
    notice("");
    await action();
  } catch (e) {
    notice(String(e), true);
  }
  await refresh();
}

const reversalText: Record<Request["reversal"], string> = {
  undo: "Can be undone afterwards from Activity.",
  snapshot: "A snapshot is taken first, so it can be undone from Activity.",
  none: "Cannot be undone. This tool is approved one call at a time.",
};

function renderRequests(list: Request[]): void {
  badge.hidden = list.length === 0;
  badge.textContent = String(list.length);
  requestsEl.replaceChildren(
    ...list.map((r) => {
      const li = el("li", "request");
      li.dataset.requestId = String(r.id);
      const head = el("div", "req-head");
      head.append(el("strong", "", `${r.client} wants to use ${r.tool}`));
      const desc = el("p", "req-desc", `${r.app}: ${r.description}`);
      const args = el("pre", "req-args", JSON.stringify(r.arguments, null, 2).slice(0, 2000));
      const rev = el("p", r.reversal === "none" ? "req-warn" : "req-note", reversalText[r.reversal]);
      const row = el("div", "row");
      const decide = (decision: string) => () => invoke("mcp_decide", { id: r.id, decision });
      row.append(button("Allow once", "primary small", `Allow ${r.tool} once`, decide("allow_once")));
      if (r.can_remember) {
        row.append(button("Always allow", "small", `Always allow ${r.tool}`, decide("allow_always")));
      }
      row.append(button("Deny", "small", `Deny ${r.tool}`, decide("deny")));
      row.append(button("Always deny", "small", `Always deny ${r.tool}`, decide("deny_always")));
      li.append(head, desc, args, rev, row);
      return li;
    }),
  );
  if (!list.length) requestsEl.append(el("li", "empty", "No agent is waiting for approval."));
}

function when(secs: number): string {
  return new Date(secs * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

function renderActivity(list: Call[]): void {
  activityEl.replaceChildren(
    ...list.map((c) => {
      const li = el("li", "call");
      li.dataset.callId = String(c.id);
      const text = el("div", "call-text");
      text.append(el("strong", "", c.tool));
      text.append(el("span", "call-meta", `${when(c.at)} · ${c.client} · ${c.approval} · ${c.outcome}${c.undone_at ? " · undone" : ""}`));
      li.append(text);
      if (c.can_undo) li.append(button("Undo", "small", `Undo ${c.tool} call ${c.id}`, () => invoke("mcp_undo", { callId: c.id })));
      return li;
    }),
  );
  if (!list.length) activityEl.append(el("li", "empty", "No agent has used an app yet."));
}

function renderGrants(list: Grant[]): void {
  grantsEl.replaceChildren(
    ...list.map((g) => {
      const li = el("li", "grant");
      li.append(el("span", "", `${g.decision === "allow" ? "Always allowed" : "Always denied"}: ${g.tool}`));
      li.append(button("Forget", "small", `Forget decision for ${g.tool}`, () => invoke("mcp_revoke", { tool: g.tool })));
      return li;
    }),
  );
  if (!list.length) grantsEl.append(el("li", "empty", "Write tools ask each time until you choose Always."));
}

async function refresh(): Promise<void> {
  try {
    const pending = await invoke<Request[]>("mcp_pending");
    renderRequests(pending);
    if (!agentsTab.hidden) {
      renderActivity(await invoke<Call[]>("mcp_activity"));
      renderGrants(await invoke<Grant[]>("mcp_grants"));
    }
  } catch (e) {
    notice(String(e), true);
  }
}

async function loadSetup(): Promise<void> {
  try {
    const s = await invoke<{ path: string; installed: boolean; config: string; claude_code: string }>("mcp_setup");
    $("#setup-claude").textContent = s.claude_code;
    $("#setup-config").textContent = s.config;
    document.querySelectorAll<HTMLButtonElement>("[data-copy]").forEach((b) =>
      b.addEventListener("click", () => {
        const text = b.dataset.copy === "claude" ? s.claude_code : s.config;
        void navigator.clipboard.writeText(text).then(
          () => notice("Copied."),
          () => notice("Copy failed; select the text instead.", true),
        );
      }),
    );
  } catch {
    /* setup details are informational */
  }
}

appsBtn.addEventListener("click", () => show("apps"));
agentsBtn.addEventListener("click", () => show("agents"));
window.addEventListener("portal-approval", () => show("agents"));
setInterval(() => void refresh(), 1500);
void loadSetup();
void refresh();
