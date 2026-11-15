// Sample Jobs: background work through the runtime's durable job system (JOB-07).
const $ = (sel) => document.querySelector(sel);
const listEl = $("#jobs"), statusEl = $("#status"), result = $("#result");

function status(text, isError = false) {
  statusEl.textContent = text;
  statusEl.className = isError ? "error" : "";
}

function describe(job) {
  const pct = Math.round(job.progress * 100);
  switch (job.state) {
    case "running": return `Running · ${pct}% · attempt ${job.attempt}`;
    case "queued": return job.attempt > 0 ? `Queued to resume · ${pct}%` : "Queued";
    case "succeeded": return `Done · counted to ${job.result?.counted}` +
      (job.result?.resumed_from ? ` (resumed from ${job.result.resumed_from})` : "");
    case "failed": return `Failed · ${job.error ?? "unknown error"}`;
    case "cancelled": return `Cancelled at ${pct}%`;
    case "interrupted": return `Interrupted · ${job.message ?? ""}`;
    default: return job.state;
  }
}

function render(jobs) {
  listEl.replaceChildren(...jobs.map((job) => {
    const li = document.createElement("li");
    li.dataset.jobId = job.id;
    li.dataset.state = job.state;
    const h = document.createElement("h2");
    h.textContent = `Count to ${job.params?.to ?? "?"}`;
    const bar = document.createElement("progress");
    bar.max = 1; bar.value = job.progress;
    bar.setAttribute("aria-label", `Progress of job counting to ${job.params?.to}`);
    const p = document.createElement("p"); p.textContent = describe(job);
    li.append(h, bar, p);
    if (job.state === "running" || job.state === "queued" || job.state === "interrupted") {
      const cancel = document.createElement("button");
      cancel.type = "button"; cancel.textContent = "Cancel";
      cancel.addEventListener("click", () => Arcore.jobs.cancel(job.id).then(refresh, (e) => status(String(e), true)));
      li.append(cancel);
    }
    return li;
  }));
}

async function refresh() {
  try {
    const jobs = await Arcore.jobs.list();
    render(jobs);
    const active = jobs.filter((j) => j.state === "running" || j.state === "queued").length;
    status(active ? `${active} active job(s)` : jobs.length ? "No active jobs." : "No jobs yet.");
  } catch (err) {
    status(String(err), true);
  }
}

$("#submit").addEventListener("submit", async (e) => {
  e.preventDefault();
  const to = Number($("#to").value);
  const stepMs = Math.round(Number($("#step").value) * 1000);
  try {
    await Arcore.jobs.submit("count-to", { to, step_ms: stepMs });
    await refresh();
  } catch (err) {
    status(String(err), true);
  }
});

$("#probe").addEventListener("click", async () => {
  try {
    await Arcore.storage.query("SELECT 1");
    result.textContent = "Unexpected: storage access was allowed.";
    result.className = "ok";
  } catch (err) {
    result.textContent = `Denied as expected: ${err}`;
    result.className = "";
  }
});

refresh();
setInterval(refresh, 1000);

// This preference belongs only to this app; Follow Hub clears the override.
const themePicker = document.querySelector("#app-theme");
Arcore.theme.subscribe(state => { themePicker.value = state.preference; });
themePicker.addEventListener("change", async () => {
  themePicker.disabled = true;
  try { await Arcore.theme.set(themePicker.value); }
  catch (error) { await Arcore.theme.get(); const status = document.querySelector("#status"); if (status) status.textContent = `Could not save theme: ${error}`; }
  finally { themePicker.disabled = false; }
});
