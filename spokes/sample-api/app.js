// Sample Tasks: plain fetch() to a relative /api, answered by the spoke's native
// service through the Hub and runtime. The page needs no SDK for this.
const $ = (sel) => document.querySelector(sel);
const form = $("#add"), titleEl = $("#title"), listEl = $("#tasks"), statusEl = $("#status");

function status(text, isError = false) {
  statusEl.textContent = text;
  statusEl.className = isError ? "error" : "";
}

async function api(method, path, body) {
  const res = await fetch(`/api/${path}`, {
    method,
    headers: body === undefined ? {} : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) throw new Error(`${res.status} ${await res.text()}`);
  return res.status === 204 ? null : res.json();
}

async function refresh() {
  const tasks = await api("GET", "tasks/");
  listEl.replaceChildren(...tasks.map((t) => {
    const li = document.createElement("li");
    li.dataset.taskId = String(t.id);
    const label = document.createElement("label");
    const box = document.createElement("input");
    box.type = "checkbox"; box.checked = t.done;
    box.addEventListener("change", () => run(() => api("PATCH", `tasks/${t.id}/`, { done: box.checked })));
    const text = document.createElement("span"); text.textContent = t.title;
    label.append(box, text);
    const del = document.createElement("button");
    del.type = "button"; del.textContent = "Delete";
    del.setAttribute("aria-label", `Delete ${t.title}`);
    del.addEventListener("click", () => run(() => api("DELETE", `tasks/${t.id}/`)));
    li.append(label, del);
    return li;
  }));
  status(tasks.length ? `${tasks.length} task(s)` : "No tasks yet.");
}

async function run(action) {
  try {
    await action();
    await refresh();
  } catch (e) {
    status(`Could not reach the backend: ${e.message}`, true);
  }
}

form.addEventListener("submit", (e) => {
  e.preventDefault();
  const title = titleEl.value.trim();
  if (!title) return;
  run(async () => {
    await api("POST", "tasks/", { title });
    titleEl.value = "";
  });
});

(async () => {
  await run(async () => {});
  try {
    const info = await api("GET", "info/");
    $("#backend").textContent = `Backend process ${info.pid}, data in ${info.data_dir}`;
  } catch { /* status already shows the error */ }
})();

// This preference belongs only to this app; Follow Hub clears the override.
const themePicker = document.querySelector("#app-theme");
Arcore.theme.subscribe(state => { themePicker.value = state.preference; });
themePicker.addEventListener("change", async () => {
  themePicker.disabled = true;
  try { await Arcore.theme.set(themePicker.value); }
  catch (error) { await Arcore.theme.get(); const status = document.querySelector("#status"); if (status) status.textContent = `Could not save theme: ${error}`; }
  finally { themePicker.disabled = false; }
});
