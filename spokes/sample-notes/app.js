// Sample Notes: CRUD through the runtime's per-app encrypted storage (UI-01).
// All data access goes through window.Arcore; this page has no other privileges.
const $ = (sel) => document.querySelector(sel);
const form = $("#editor"), idEl = $("#note-id"), titleEl = $("#title"), bodyEl = $("#body");
const saveBtn = $("#save"), cancelBtn = $("#cancel"), listEl = $("#notes"), statusEl = $("#status");

function status(text, isError = false) {
  statusEl.textContent = text;
  statusEl.className = isError ? "error" : "";
}

async function init() {
  await Arcore.storage.execute(
    "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL DEFAULT '', updated_at INTEGER NOT NULL)"
  );
  await refresh();
}

async function refresh() {
  const res = await Arcore.storage.query("SELECT id, title, body FROM notes ORDER BY updated_at DESC, id DESC");
  listEl.replaceChildren(...res.rows.map(([id, title, body]) => {
    const li = document.createElement("li");
    const h = document.createElement("h2"); h.textContent = title;
    const p = document.createElement("p"); p.textContent = body;
    const row = document.createElement("div"); row.className = "row";
    const edit = document.createElement("button"); edit.type = "button"; edit.textContent = "Edit";
    edit.setAttribute("aria-label", `Edit ${title}`);
    edit.addEventListener("click", () => startEdit(id, title, body));
    const del = document.createElement("button"); del.type = "button"; del.textContent = "Delete";
    del.setAttribute("aria-label", `Delete ${title}`);
    del.addEventListener("click", () => remove(id));
    row.append(edit, del);
    li.append(h, p, row);
    return li;
  }));
  status(res.rows.length ? `${res.rows.length} note(s)` : "No notes yet.");
}

function startEdit(id, title, body) {
  idEl.value = String(id); titleEl.value = title; bodyEl.value = body;
  saveBtn.textContent = "Save changes"; cancelBtn.hidden = false; titleEl.focus();
}

function resetForm() {
  form.reset(); idEl.value = ""; saveBtn.textContent = "Add note"; cancelBtn.hidden = true;
}

async function remove(id) {
  await Arcore.storage.execute("DELETE FROM notes WHERE id = ?1", [id]);
  if (idEl.value === String(id)) resetForm();
  await refresh();
}

form.addEventListener("submit", async (e) => {
  e.preventDefault();
  const now = Date.now();
  try {
    if (idEl.value) {
      await Arcore.storage.execute("UPDATE notes SET title = ?1, body = ?2, updated_at = ?3 WHERE id = ?4",
        [titleEl.value, bodyEl.value, now, Number(idEl.value)]);
    } else {
      await Arcore.storage.execute("INSERT INTO notes (title, body, updated_at) VALUES (?1, ?2, ?3)",
        [titleEl.value, bodyEl.value, now]);
    }
    resetForm();
    await refresh();
  } catch (err) {
    status(String(err), true);
  }
});
cancelBtn.addEventListener("click", resetForm);

init().catch((err) => status(String(err), true));

// This preference belongs only to this app; Follow Hub clears the override.
const themePicker = document.querySelector("#app-theme");
Arcore.theme.subscribe(state => { themePicker.value = state.preference; });
themePicker.addEventListener("change", async () => {
  themePicker.disabled = true;
  try { await Arcore.theme.set(themePicker.value); }
  catch (error) { await Arcore.theme.get(); const status = document.querySelector("#status"); if (status) status.textContent = `Could not save theme: ${error}`; }
  finally { themePicker.disabled = false; }
});
