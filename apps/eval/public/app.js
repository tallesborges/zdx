import { renderMarkdown } from "./markdown.js";
import { PRESETS, createComposer } from "./compose.js";

const VIEWPORT_PRESETS = [
  { id: "phone", label: "390", width: 390, height: 844 },
  { id: "tablet", label: "768", width: 768, height: 1024 },
  { id: "desktop", label: "1280", width: 1280, height: 800 },
  { id: "wide", label: "1440", width: 1440, height: 900 },
];

const state = {
  status: null,
  cases: [],
  selectedCaseId: null,
  caseDetail: null,
  roleFilter: "all",
  verdictFilter: "all",
  searchQuery: "",
  selectedRunIds: [], // 1 run = inspect; 2 runs = compare side-by-side
  outputMode: "rendered", // rendered | source | text
  viewport: { width: 1280, height: 800, preset: "desktop" },
  scaleMode: "fit", // fit | actual
  activeDrawer: null, // null | "cases" | "details" | "verdict"
  textCache: new Map(),
  textFormat: "md", // md | raw
  view: "case", // case | new
  models: null,
  modelsError: null,
  pollTimer: null,
  lastDetailJson: "",
  judgeUi: freshJudgeUi(),
  reqUi: null, // { runId, summary, callIndex, call, loading, error, showRaw, removing }
};

function freshJudgeUi() {
  return {
    metricId: "fit",
    model: "",
    thinking: "",
    confirm: false,
    preview: null,
    previewError: null,
    loadingPreview: false,
    showPayload: false,
    evidenceOk: false,
    sending: false,
    adding: false,
    showJson: false,
    finding: null, // { run, i }
    open: {},
  };
}

const els = {
  app: document.getElementById("app"),
  topbar: document.getElementById("topbar"),
  themeBtn: document.getElementById("theme-btn"),
  searchHint: document.getElementById("search-hint"),
  casesDrawerBtn: document.getElementById("cases-drawer-btn"),
  newExperimentBtn: document.getElementById("new-experiment-btn"),
  topbarCaseCount: document.getElementById("topbar-case-count"),
  topbarTitle: document.getElementById("topbar-title"),
  topbarRole: document.getElementById("topbar-role"),
  topbarActions: document.getElementById("topbar-actions"),
  verdictDrawerBtn: document.getElementById("verdict-drawer-btn"),
  detailsDrawerBtn: document.getElementById("details-drawer-btn"),
  workspace: document.getElementById("workspace"),
  scrim: document.getElementById("drawer-scrim"),
  casesDrawer: document.getElementById("cases-drawer"),
  detailsDrawer: document.getElementById("details-drawer"),
  verdictDrawer: document.getElementById("verdict-drawer"),
  requestsDrawer: document.getElementById("requests-drawer"),
  requestsBody: document.getElementById("requests-body"),
  requestsTitle: document.getElementById("requests-title"),
  closeRequestsBtn: document.getElementById("close-requests-btn"),
  detailsBody: document.getElementById("details-body"),
  verdictBody: document.getElementById("verdict-body"),
  dataDirPath: document.getElementById("data-dir-path"),
  reloadBtn: document.getElementById("reload-btn"),
  closeCasesBtn: document.getElementById("close-cases-btn"),
  closeDetailsBtn: document.getElementById("close-details-btn"),
  closeVerdictBtn: document.getElementById("close-verdict-btn"),
  searchInput: document.getElementById("search-input"),
  rolePills: document.getElementById("role-pills"),
  verdictPills: document.getElementById("verdict-pills"),
  caseList: document.getElementById("case-list"),
  errorDrawer: document.getElementById("error-drawer"),
};

function escapeHtml(text) {
  return String(text ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function formatMs(ms) {
  if (typeof ms !== "number" || !Number.isFinite(ms)) return "-";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function shortModel(model) {
  if (!model) return "unknown";
  const idx = model.indexOf(":");
  return idx !== -1 ? model.slice(idx + 1) : model;
}

let apiToken = sessionStorage.getItem("eval-session");

function localRequest(url, options = {}) {
  return fetch(url, { ...options, redirect: "error", credentials: "omit", mode: "same-origin",
    headers: { ...options.headers, "X-Zbench-Token": apiToken } });
}

async function fetchJson(url, options = {}) {
  const method = (options.method ?? "GET").toUpperCase();
  const headers = { ...(options.headers ?? {}) };
  if (method !== "GET") {
    headers["Content-Type"] = "application/json";
  }
  const res = await localRequest(url, { ...options, headers });
  if (!res.ok) {
    const text = await res.text();
    let message = text;
    try {
      message = JSON.parse(text).error ?? text;
    } catch {
      // plain text error
    }
    throw new Error(message || `HTTP ${res.status}`);
  }
  return res.json();
}

// Derive what was held fixed vs what varied strictly from verified run fields.
function analyzeExperiment(detail) {
  // A replayed run's saved answer carries no settings to compare.
  const runs = (detail.runs ?? []).filter((r) => !r.reference);
  const fixed = [];
  const varied = [];
  const variedKeys = [];

  if (runs.length === 0) {
    return { fixed, varied, variedKeys };
  }

  const checkField = (label, key, getter) => {
    const vals = runs.map(getter).filter((v) => v !== undefined && v !== null && v !== "");
    if (vals.length === 0) return;
    const unique = Array.from(new Set(vals.map((v) => String(v))));
    if (unique.length === 1 && vals.length === runs.length) {
      fixed.push({ key, label, value: unique[0] });
    } else if (unique.length > 1) {
      varied.push({ key, label, values: unique });
      variedKeys.push(key);
    }
  };

  checkField("model", "model", (r) => r.model);
  checkField("requested effort", "thinking", (r) => r.thinking || (r.thinking_source ? "default" : ""));
  checkField("fast", "fast", (r) => r.fast);
  if (!detail.task_kind || detail.task_kind === "role") checkField("role", "subagent", (r) => r.subagent || detail.role);

  const settingKeys = new Set();
  for (const r of runs) {
    for (const k of Object.keys(r.settings ?? {})) {
      settingKeys.add(k);
    }
  }
  for (const k of settingKeys) {
    if (k.endsWith("_note") || k === "notes") continue;
    if (k === "instructions" && detail.html_skill) {
      checkField("instructions", "settings.instructions", (r) => instructionLabel(detail, r));
      continue;
    }
    checkField(k, `settings.${k}`, (r) => r.settings?.[k]);
  }

  return { fixed, varied, variedKeys };
}

function instructionLabel(detail, run) {
  const match = detail.runs.find((r) => r.settings?.instructions === run.settings?.instructions);
  const setup = detail.configurations?.[match?.config - 1];
  return setup?.instructions === detail.html_skill?.body ? "Bundled" : `Edit ${match?.config}`;
}

function getRunVariedSummary(run, variedKeys, detail) {
  if (!variedKeys.length) return run.model;
  const parts = [];
  for (const key of variedKeys) {
    if (key === "model") {
      parts.push(run.model);
    } else if (key === "thinking") {
      parts.push(run.thinking || "default");
    } else if (key === "subagent") {
      if (run.subagent) parts.push(`+${run.subagent}`);
    } else if (key === "settings.instructions" && detail.html_skill) {
      parts.push(instructionLabel(detail, run));
    } else if (key.startsWith("settings.")) {
      const sk = key.slice("settings.".length);
      const val = run.settings?.[sk];
      if (val !== undefined) parts.push(String(val));
    }
  }
  return parts.join(" · ") || run.model;
}

// Desktop keeps the case list on screen; smaller screens open it as a drawer.
const wideLayout = window.matchMedia("(min-width: 1024px)");
let drawerReturn = null;

function drawerPanel(which) {
  return { cases: els.casesDrawer, details: els.detailsDrawer, verdict: els.verdictDrawer, requests: els.requestsDrawer }[which] ?? null;
}

function setDrawer(which) {
  if (which === "cases" && wideLayout.matches) {
    if (state.activeDrawer) setDrawer(null);
    focusCaseSearch();
    return;
  }
  const previous = state.activeDrawer;
  if (which && !previous) drawerReturn = document.activeElement;
  state.activeDrawer = which;
  els.casesDrawer.classList.toggle("hidden", which !== "cases");
  els.detailsDrawer.classList.toggle("hidden", which !== "details");
  els.verdictDrawer.classList.toggle("hidden", which !== "verdict");
  els.requestsDrawer.classList.toggle("hidden", which !== "requests");
  els.scrim.classList.toggle("hidden", !which);
  syncCasesButton();
  els.detailsDrawerBtn.setAttribute("aria-expanded", String(which === "details"));
  els.verdictDrawerBtn.setAttribute("aria-expanded", String(which === "verdict"));
  // An open drawer is modal: the rest of the page cannot take focus.
  const panel = drawerPanel(which);
  for (const name of ["cases", "details", "verdict", "requests"]) {
    const el = drawerPanel(name);
    const modal = el === panel || (name !== "cases" || !wideLayout.matches);
    if (modal) {
      el.setAttribute("role", "dialog");
      el.setAttribute("aria-modal", "true");
    } else {
      el.removeAttribute("role");
      el.removeAttribute("aria-modal");
    }
    el.inert = Boolean(which) && el !== panel;
  }
  els.topbar.inert = Boolean(which);
  els.workspace.inert = Boolean(which);
  if (which === "details") renderDetailsDrawer();
  if (which === "verdict") renderVerdictDrawer();
  if (panel && which !== previous) {
    if (which === "cases") els.searchInput.focus();
    else panel.querySelector(".drawer-header .icon-btn")?.focus();
  } else if (!which && previous) {
    if (drawerReturn?.isConnected) drawerReturn.focus();
    drawerReturn = null;
  }
}

function syncCasesButton() {
  if (wideLayout.matches) {
    els.casesDrawerBtn.removeAttribute("aria-expanded");
    els.casesDrawer.removeAttribute("role");
    els.casesDrawer.removeAttribute("aria-modal");
  } else {
    els.casesDrawerBtn.setAttribute("aria-expanded", String(state.activeDrawer === "cases"));
  }
}

function focusCaseSearch() {
  els.searchInput.focus();
  els.searchInput.select();
}

function openCaseSearch() {
  if (wideLayout.matches) setDrawer("cases");
  else if (state.activeDrawer === "cases") focusCaseSearch();
  else {
    if (state.activeDrawer) setDrawer(null);
    setDrawer("cases");
  }
}

wideLayout.addEventListener("change", () => {
  if (state.activeDrawer === "cases" && wideLayout.matches) setDrawer(null);
  else setDrawer(state.activeDrawer);
});

function applyTheme(theme, remember = true) {
  const light = theme === "light";
  document.documentElement.dataset.theme = light ? "light" : "dark";
  if (remember) sessionStorage.setItem("eval-theme", light ? "light" : "dark");
  els.themeBtn.setAttribute("aria-pressed", String(light));
  els.themeBtn.title = light ? "Switch to dark theme" : "Switch to light theme";
}

async function loadTheme() {
  try {
    applyTheme((await fetchJson("/api/preferences")).theme);
  } catch {
    // The theme is cosmetic; the tab keeps the one it shows.
  }
}

async function loadAll(preserveSelection = true) {
  const [status, casesResp] = await Promise.all([
    fetchJson("/api/status"),
    fetchJson("/api/cases"),
  ]);

  state.status = status;
  state.cases = casesResp.cases ?? [];
  state.textCache.clear();

  els.topbarCaseCount.textContent = String(state.cases.length);
  els.dataDirPath.textContent = status.data_dir;
  els.dataDirPath.title = status.data_dir;

  renderRolePills();
  renderErrors(status.errors ?? []);

  const filtered = getFilteredCases();

  if (state.view === "new" || (!preserveSelection && new URLSearchParams(window.location.search).has("new"))) {
    renderCaseList();
    if (state.view === "new" && composer.active()) composer.render();
    else openNewExperiment();
    return;
  }

  if (
    preserveSelection &&
    state.selectedCaseId &&
    filtered.some((c) => c.id === state.selectedCaseId)
  ) {
    await selectCase(state.selectedCaseId);
  } else {
    state.selectedCaseId = null;
    state.caseDetail = null;
    renderCaseList();
    renderAll();
  }
}

function getFilteredCases() {
  const q = state.searchQuery.trim().toLowerCase();
  return state.cases.filter((c) => {
    if (state.roleFilter !== "all" && c.role !== state.roleFilter) return false;
    if (state.verdictFilter !== "all" && c.verdict_status !== state.verdictFilter) return false;
    if (!q) return true;
    const hay = [c.title, c.id, c.role, ...(c.tags ?? []), ...(c.models ?? [])]
      .join(" ")
      .toLowerCase();
    return hay.includes(q);
  });
}

function renderRolePills() {
  const roles = state.status?.roles ?? [];
  const items = [{ name: "all", label: `All (${state.cases.length})` }].concat(
    roles.map((r) => ({ name: r.name, label: `${r.name} (${r.count})` })),
  );
  if (state.roleFilter !== "all" && !roles.some((r) => r.name === state.roleFilter)) {
    state.roleFilter = "all";
  }
  els.rolePills.innerHTML = items
    .map(
      (item) =>
        `<button type="button" class="pill ${state.roleFilter === item.name ? "active" : ""}" data-role="${escapeHtml(item.name)}">${escapeHtml(item.label)}</button>`,
    )
    .join("");
}

function renderErrors(errors) {
  if (!errors.length) {
    els.errorDrawer.classList.add("hidden");
    els.errorDrawer.innerHTML = "";
    return;
  }
  els.errorDrawer.classList.remove("hidden");
  els.errorDrawer.innerHTML =
    `<strong>Skipped ${errors.length} invalid case(s):</strong>` +
    errors
      .map((e) => `<div class="mono">${escapeHtml(e.path)}: ${escapeHtml(e.message)}</div>`)
      .join("");
}

function caseStatus(c) {
  if (c.active) return ["running", "running"];
  if (c.verdict_status === "decided") return ["decided", c.winner_label ? `${c.winner_label} picked` : "decided"];
  if (c.verdict_status === "tie") return ["tie", "tie"];
  return ["pending", "undecided"];
}

function renderCaseList() {
  const filtered = getFilteredCases();
  if (!filtered.length) {
    els.caseList.innerHTML = `<div class="case-empty">No matching cases.</div>`;
    return;
  }
  const focusedId = document.activeElement?.closest?.("#case-list [data-case-id]")?.dataset.caseId;

  els.caseList.innerHTML = filtered
    .map((c) => {
      const active = state.view === "case" && c.id === state.selectedCaseId;
      const [statusClass, statusLabel] = caseStatus(c);
      return `
        <button type="button" class="case-item ${active ? "active" : ""}" data-case-id="${escapeHtml(c.id)}" title="${escapeHtml(c.title)}"${active ? ` aria-current="true"` : ""}>
          <span class="case-item-title">${escapeHtml(c.title)}</span>
          <span class="case-item-meta">${escapeHtml(c.role)} · ${c.run_count} run${c.run_count === 1 ? "" : "s"} · <span class="case-status ${statusClass}">${escapeHtml(statusLabel)}</span></span>
        </button>
      `;
    })
    .join("");
  if (focusedId) els.caseList.querySelector(`[data-case-id="${CSS.escape(focusedId)}"]`)?.focus();
}

async function selectCase(caseId) {
  state.selectedCaseId = caseId;
  state.view = "case";

  window.history.replaceState(null, "", "/");

  const resp = await fetchJson(`/api/cases/${encodeURIComponent(caseId)}`);
  const detail = resp.case;
  const sameCase = state.caseDetail?.id === caseId;
  state.caseDetail = detail;
  state.lastDetailJson = JSON.stringify(detail);
  if (!sameCase) {
    state.judgeUi = freshJudgeUi();
    const last = (detail.judgments ?? []).at(-1);
    if (last) state.judgeUi.model = last.model;
  }
  if (detail.kind === "experiment" && !detail.blind) {
    ensureModels().then(() => {
      if (state.view === "case" && state.selectedCaseId === caseId) renderWorkspace();
    });
  }

  const runs = detail.runs ?? [];
  // With repeats, open on trial 1 of the first two models; else the first two runs.
  const firstTrials = runs.filter((r) => (r.trial ?? 1) === 1);
  state.selectedRunIds = (detail.repeats > 1 && firstTrials.length > 1 ? firstTrials : runs).slice(0, 2).map((r) => r.id);
  state.outputMode = detail.artifact_count > 0 || detail.role === "html-artifact-specialist" ? "rendered" : "text";

  if (detail.viewport) {
    state.viewport = {
      width: detail.viewport.width,
      height: detail.viewport.height,
      preset: detail.viewport.preset ?? "custom",
    };
  }

  renderCaseList();
  renderAll();
  schedulePoll();
}

// Refreshes a case with active runs without resetting the user's selection.
function schedulePoll() {
  clearTimeout(state.pollTimer);
  if (state.view !== "case" || !state.caseDetail?.active) return;
  const caseId = state.caseDetail.id;
  state.pollTimer = setTimeout(async () => {
    if (state.view !== "case" || state.selectedCaseId !== caseId) return;
    try {
      const resp = await fetchJson(`/api/cases/${encodeURIComponent(caseId)}`);
      const json = JSON.stringify(resp.case);
      if (json !== state.lastDetailJson && state.selectedCaseId === caseId) {
        state.lastDetailJson = json;
        state.caseDetail = resp.case;
        state.textCache.clear();
        renderTopbar();
        renderWorkspace();
        if (!resp.case.active) {
          const casesResp = await fetchJson("/api/cases");
          state.cases = casesResp.cases ?? [];
          renderCaseList();
        }
      }
    } catch {
      // keep polling; a transient error should not stop status updates
    }
    schedulePoll();
  }, 1500);
}

function toggleRunSelection(runId) {
  const idx = state.selectedRunIds.indexOf(runId);
  if (idx !== -1) {
    if (state.selectedRunIds.length === 1) return; // keep at least one visible
    state.selectedRunIds = state.selectedRunIds.filter((id) => id !== runId);
  } else if (state.selectedRunIds.length < 2) {
    state.selectedRunIds = [...state.selectedRunIds, runId];
  } else {
    state.selectedRunIds = [state.selectedRunIds[0], runId];
  }
  renderWorkspace();
}

function renderTopbar() {
  const detail = state.caseDetail;
  if (state.view === "new") {
    els.topbarTitle.textContent = "New experiment";
    els.topbarRole.classList.add("hidden");
    els.topbarActions.classList.add("hidden");
    return;
  }
  if (!detail) {
    els.topbarTitle.textContent = "ZDX Eval";
    els.topbarRole.classList.add("hidden");
    els.topbarActions.classList.add("hidden");
    return;
  }

  els.topbarTitle.textContent = detail.title;
  els.topbarRole.textContent = detail.legacy ? "Legacy · read only" : detail.role;
  els.topbarRole.classList.remove("hidden");
  els.topbarActions.classList.toggle("hidden", Boolean(detail.blind));
}

function renderEmptyState() {
  els.workspace.innerHTML = `
    <section class="eval-intro">
      <span class="mono">ZDX / EVAL</span>
      <h2>Compare one task across setups.</h2>
      <p>Test any prompt, or start from a ZDX feature or an earlier run. Vary the model, reasoning, or wording, review the results blind, then reveal timing, tokens, and cost.</p>
      <div class="form-actions"><button type="button" class="btn btn-primary" id="empty-new-btn">New experiment</button>
        <button type="button" class="btn" id="browse-btn">Browse saved cases (${state.cases.length})</button></div>
      <p class="local-note">Cases stay on this computer. Launching a trial or sending a judgment shares its inputs with the providers you review.</p>
    </section>
  `;

  document.getElementById("empty-new-btn")?.addEventListener("click", () => openNewExperiment());
  document.getElementById("browse-btn").addEventListener("click", () => setDrawer("cases"));
}

const ARTIFACT_STATE = {
  captured: "HTML",
  ambiguous: "HTML (several)",
  missing: "no HTML",
  outside: "HTML outside folder",
  "no-folder": "no HTML",
};

function artifactCell(run) {
  const finished = run.status === "completed" || run.status === "failed" || run.status === "canceled";
  if (!finished) return `<span class="muted">...</span>`;
  const a = run.artifact;
  if (!a) return `<span class="muted">-</span>`;
  const cls = a.status === "captured" ? "badge-picked" : a.status === "ambiguous" ? "badge-pending" : "badge-error";
  return `<span class="badge ${cls}" title="${escapeHtml(a.note ?? "")}">${escapeHtml(ARTIFACT_STATE[a.status] ?? a.status)}</span>`;
}

function artifactMessage(run) {
  const a = run.artifact;
  if (!a) return "No HTML page attached to this run.";
  if (a.status === "outside") return `No HTML in the run's artifact folder. It wrote HTML elsewhere: ${(a.html_written_outside ?? []).join(", ")} (not copied).`;
  if (a.status === "no-folder") return "The run created no artifact folder, so there is no page.";
  if (a.note) return a.note;
  return "No HTML page in the run's artifact folder.";
}

function renderRunPane(detail, run, variedKeys) {
  const variedText = getRunVariedSummary(run, variedKeys, detail);
  const elapsed = run.timing?.total_ms !== undefined ? formatMs(run.timing.total_ms) : null;
  const metaText = detail.blind ? "" : [variedText, elapsed].filter(Boolean).join(" · ");
  const isSingle = state.selectedRunIds.length === 1;

  let bodyHtml = "";
  if (run.status && run.status !== "completed") {
    const progress = [
      run.steps ? `${run.steps} actions` : null,
      run.files_read?.length ? `${run.files_read.length} files read` : null,
    ]
      .filter(Boolean)
      .join(" · ");
    const message =
      run.status === "running"
        ? `Running${progress ? ` · ${progress}` : ""}...`
        : run.status === "queued"
          ? "Queued..."
          : run.status === "canceled"
            ? "Canceled."
            : run.status === "unavailable"
              ? "No result for this run."
              : `Failed: ${run.error ?? "unknown error"}`;
    bodyHtml = `<div class="empty-pane ${run.status === "failed" ? "pane-error" : ""}">${escapeHtml(message)}</div>`;
  } else if (state.outputMode === "rendered") {
    if (run.has_artifact) {
      const url = `/api/cases/${encodeURIComponent(detail.id)}/runs/${encodeURIComponent(run.id)}/artifact`;
      bodyHtml = `
        <div class="stage-wrap" data-stage-pane="${escapeHtml(run.id)}">
          <div class="viewport-outer" data-viewport-outer>
            <div class="viewport-inner" data-viewport-inner>
              <iframe
                class="artifact-iframe"
                sandbox=""
                referrerpolicy="no-referrer"
                title="${escapeHtml(run.label)}"
                data-preview="${url}"
                width="${state.viewport.width}"
                height="${state.viewport.height}"
              ></iframe>
            </div>
          </div>
        </div>
        <div class="stage-foot">
          <span data-scale-readout>${state.viewport.width} x ${state.viewport.height}</span>
          <span>${run.artifact?.status === "ambiguous" ? `<span class="warn" title="${escapeHtml(run.artifact.note ?? "")}">several pages · </span>` : ""}${escapeHtml(run.artifact_file ?? "")}</span>
        </div>
      `;
    } else if (detail.role === "html-artifact-specialist") {
      bodyHtml = `<div class="empty-pane">${detail.blind ? "No preview. Reveal to inspect this run." : `${escapeHtml(artifactMessage(run))} The text reply is under Text.`}</div>`;
    } else if (run.has_output) {
      bodyHtml = answerBlock(detail, run, "Loading output...");
    } else {
      bodyHtml = `<div class="empty-pane">No output file attached to this run.</div>`;
    }
  } else if (state.outputMode === "source") {
    const key = `${detail.id}:${run.id}:source`;
    bodyHtml = run.has_artifact
      ? `<pre class="text-output-view" data-lazy-text="source" data-run-id="${escapeHtml(run.id)}">${escapeHtml(state.textCache.get(key) ?? "Loading HTML source...")}</pre>`
      : `<div class="empty-pane">No HTML file attached to this run.</div>`;
  } else {
    const key = `${detail.id}:${run.id}:output`;
    bodyHtml = run.has_output
      ? answerBlock(detail, run, "Loading text output...")
      : `<div class="empty-pane">No text output attached to this run.</div>`;
  }

  const toolSummary = Object.entries(run.tool_counts ?? {})
    .map(([name, n]) => `${name} ${n}`)
    .join(" · ");
  const readsHtml =
    detail.kind === "experiment" && detail.workspace && detail.tool_profile?.read_tracking !== "no tools run"
      ? `<details class="reads-strip">
          <summary>${run.files_read?.length ?? 0} ${(run.files_read?.length ?? 0) === 1 ? "file" : "files"} read${run.files_written?.length ? ` · ${run.files_written.length} written` : ""}${run.bash_commands ? ` · ${run.bash_commands} bash (reads not tracked)` : ""}${run.search_exposed?.length ? ` · ${run.search_exposed.length} seen in search` : ""}</summary>
          <div class="reads-list mono">${
            (run.files_read ?? [])
              .map((f) => `<div>${escapeHtml(f.path)} <span class="muted">${escapeHtml(f.ranges.join(", "))}</span>${f.outside_root ? ` <span class="warn">outside root</span>` : ""}</div>`)
              .join("") || "<div class=\"muted\">None.</div>"
          }${(run.files_written ?? []).length ? `<div class="muted">written:</div>${run.files_written.map((w) => `<div>${escapeHtml(w.path)}${w.in_artifact_dir ? "" : ` <span class="warn">outside artifact folder</span>`}</div>`).join("")}` : ""}${toolSummary ? `<div class="muted">tools: ${escapeHtml(toolSummary)}</div>` : ""}${run.served_by?.length ? `<div class="muted">served by: ${escapeHtml(run.served_by.join(", "))}</div>` : ""}</div>
        </details>`
      : "";

  return `
    <article class="run-pane" data-run-pane="${escapeHtml(run.id)}">
      <header class="pane-bar">
        <div class="pane-bar-left">
          <span class="pane-label">${escapeHtml(runTitle(run))}</span>
          <span class="pane-meta">${escapeHtml(metaText)}</span>
        </div>
        <div class="pane-bar-right">
          ${detail.kind === "experiment" && !detail.blind ? `<button type="button" class="btn btn-sm" data-requests-run="${escapeHtml(run.id)}" title="What ZDX sent to the model for this run">Requests</button>` : ""}
          ${run.has_output ? `<button type="button" class="btn btn-sm" data-copy-run="${escapeHtml(run.id)}" title="Copy the saved answer text">Copy</button>` : ""}
          <button
            type="button"
            class="btn btn-sm"
            data-focus-run="${escapeHtml(run.id)}"
          >
            ${isSingle ? "Compare 2" : "Focus"}
          </button>
        </div>
      </header>
      ${readsHtml}
      ${renderJudgePane(detail, run)}
      ${bodyHtml}
    </article>
  `;
}

const BUILTIN_JUDGE_METRICS = [
  { id: "fit", name: "Answers prompt", kind: "fit", desc: "Checks each part your prompt asks for. From the answer text only; it can't check facts against your files." },
  { id: "concise", name: "Concise", kind: "concise", desc: "Flags passages that don't help. Word count is measured, not judged." },
];

const JUDGE_COLUMNS = {
  fit: [
    { k: "answered", h: "Answered" },
    { k: "missing", h: "Missing", bad: true },
    { k: "unclear", h: "Unclear", warn: true },
    { k: "rating", h: "Rating", rating: true },
  ],
  concise: [
    { k: "offtopic", h: "Off-topic", bad: true },
    { k: "words", h: "Words" },
    { k: "rating", h: "Rating", rating: true },
  ],
  custom: [
    { k: "rating", h: "Rating", rating: true },
    { k: "note", h: "Note", text: true },
  ],
};

const VERDICT_LABEL = { yes: "yes", partly: "partly", missing: "missing", unclear: "unclear", offtopic: "off-topic", good: "good", bad: "bad" };

function judgeMetrics(detail) {
  const custom = (detail.judge_metrics ?? []).map((m) => ({
    id: m.id,
    name: m.name,
    kind: "custom",
    desc: "Your metric, rated 1 to 5 with quotes. From the answer text only.",
  }));
  const own = detail.criteria?.trim()
    ? [{ id: "criteria", name: "Meets your criteria", kind: "custom", desc: "Your success criteria, rated 1 to 5 with quotes. From the answer text only." }]
    : [];
  return [...own, ...BUILTIN_JUDGE_METRICS, ...custom];
}

function currentMetric(detail) {
  const list = judgeMetrics(detail);
  return list.find((m) => m.id === state.judgeUi.metricId) ?? list[0];
}

function latestJudgment(detail, metricId) {
  const list = (detail.judgments ?? []).filter((j) => j.metric?.id === metricId);
  return list.at(-1) ?? null;
}

function judgeResultFor(detail, runId) {
  const j = latestJudgment(detail, currentMetric(detail).id);
  return j ? j.results?.[runId] ?? null : null;
}

function canJudge(detail) {
  return detail.kind === "experiment" && !detail.blind && detail.role !== "html-artifact-specialist" &&
    detail.runs.some((r) => r.status === "completed" && r.has_output);
}

function judgeCell(col, res) {
  if (!res) return `<span class="muted">-</span>`;
  if (res.status === "queued" || res.status === "running") return `<span class="skel"></span>`;
  if (res.status === "failed") return `<span class="badge badge-error" title="${escapeHtml(res.error ?? "")}">error</span>`;
  const f = res.fields ?? {};
  if (col.k === "answered") return `<span class="mono">${f.answered ?? 0}/${f.parts ?? 0}</span>`;
  const v = f[col.k];
  if (col.rating) {
    if (typeof v !== "number") return `<span class="muted">unclear</span>`;
    return `<span class="meter"><i>${[1, 2, 3, 4, 5].map((n) => `<b class="${n <= v ? "on" : ""}"></b>`).join("")}</i>${v}</span>`;
  }
  if (col.text) return `<span class="note-cell" title="${escapeHtml(v ?? "")}">${escapeHtml(v ?? "")}</span>`;
  const cls = v === 0 ? "zero" : col.bad ? "bad" : col.warn ? "warn" : "";
  return `<span class="cnt ${cls}">${escapeHtml(v ?? "-")}</span>`;
}

const ICONS = {
  reload: `<svg viewBox="0 0 24 24"><path d="M20 11a8 8 0 1 0-2.3 5.7"/><path d="M20 4v7h-7"/></svg>`,
  plus: `<svg viewBox="0 0 24 24"><path d="M12 5v14M5 12h14"/></svg>`,
  json: `<svg viewBox="0 0 24 24"><path d="M8 4c-2 0-3 1-3 3v2c0 1.5-1 3-2 3 1 0 2 1.5 2 3v2c0 2 1 3 3 3M16 4c2 0 3 1 3 3v2c0 1.5 1 3 2 3-1 0-2 1.5-2 3v2c0 2-1 3-3 3"/></svg>`,
};

function renderJudgeStrip(detail) {
  const ju = state.judgeUi;
  const metric = currentMetric(detail);
  const j = latestJudgment(detail, metric.id);
  const running = j?.status === "running";
  const models = state.models ?? [];
  const spec = ju.model ? `${ju.model}${ju.thinking ? `@${ju.thinking}` : ""}` : "";
  const jSpec = j ? `${j.model}${j.thinking ? `@${j.thinking}` : ""}` : "";

  let status;
  if (running) status = `<span class="js-status">judging...</span>`;
  else if (j && spec && jSpec !== spec) status = `<span class="js-status stale">${escapeHtml(shortModel(j.model))} result · refresh for ${escapeHtml(shortModel(ju.model))}</span>`;
  else if (j) status = `<span class="js-status">${escapeHtml(shortModel(j.model))} · ${escapeHtml(new Date(j.created_at).toLocaleString())}</span>`;
  else status = `<span class="js-status">not judged</span>`;

  const p = ju.preview;
  let confirmHtml = "";
  if (ju.confirm) {
    if (ju.loadingPreview) {
      confirmHtml = `<div class="confirm"><span class="grow muted">Preparing payload...</span></div>`;
    } else if (ju.previewError) {
      confirmHtml = `<div class="confirm"><span class="grow pane-error">${escapeHtml(ju.previewError)}</span><button type="button" class="btn-ghost" data-judge-act="cancel">Close</button></div>`;
    } else if (p) {
      const w = p.warnings;
      const notes = [
        w.model_names.length ? `<span class="warn">Answers mention model names: ${escapeHtml(w.model_names.join(", "))}.</span>` : "No model names in answers.",
        w.same_model_as.length ? `<span class="warn">Same model as ${escapeHtml(w.same_model_as.join(", "))}.</span>` : "",
        w.redacted_paths ? `${w.redacted_paths} local path${w.redacted_paths > 1 ? "s" : ""} replaced.` : "",
        p.skipped.length ? `Skipped: ${escapeHtml(p.skipped.map((s) => `${s.run_id} (${s.reason})`).join(", "))}.` : "",
      ].filter(Boolean);
      const chars = (n) => n.toLocaleString("en-US");
      const evidence = p.calls.map((c) => {
        const e = c.evidence ?? {};
        const what = e.kind === "sent input"
          ? `its own sent input (${e.system_chars ? `system prompt ${chars(e.system_chars)} + ` : ""}message ${chars(e.user_chars)} chars)`
          : e.kind === "original input"
            ? `the original input that answer replied to, as saved at import (${e.system_chars ? `system prompt ${chars(e.system_chars)} + ` : ""}message ${chars(e.user_chars)} chars), not the current task`
            : "the shared saved prompt only (an older case)";
        return `<li><span class="mono">${escapeHtml(c.run_id)}</span>: ${escapeHtml(what)}, the metric, and its answer.${e.note ? ` ${escapeHtml(e.note)}` : ""}</li>`;
      }).join("");
      const route = p.route;
      confirmHtml = `
        <div class="confirm">
          <span class="grow">Sends ${p.calls.length} call${p.calls.length > 1 ? "s" : ""} to <b class="mono">${escapeHtml(route.model)}</b> at <b class="mono">${escapeHtml(route.destination)}</b> <span class="muted mono" title="Fingerprint of the full address, which can hold private parts">#${escapeHtml(route.destination_id.slice(0, 8))}</span>, effort ${escapeHtml(p.effort)}. Each call checks that ZDX would send exactly this, to this account and address, before it sends. Each call carries:
            <ul class="judge-evidence">${evidence}</ul>
            No tools or traces are attached. Runs are not repeated. ${notes.join(" ")}</span>
          <button type="button" class="btn-ghost" data-judge-act="payload">${ju.showPayload ? "Hide payload" : "Payload"}</button>
          <button type="button" class="btn-ghost" data-judge-act="cancel">Cancel</button>
        </div>
        <label class="check-row confirm-row"><input type="checkbox" id="judge-ok" ${ju.evidenceOk ? "checked" : ""}>
          <span>I checked what each call sends. Open Payload to read every call in full.</span></label>
        <div class="confirm"><span class="grow"></span>
          <button type="button" class="btn btn-primary" data-judge-act="send" ${ju.sending || !ju.evidenceOk ? "disabled" : ""}>${ju.sending ? "Sending..." : "Send"}</button>
        </div>`;
      confirmHtml += `
        ${
          ju.showPayload
            ? `<pre class="code-block payload-block">${escapeHtml(
                p.calls.map((c, i) => `to ${p.route.model} at ${p.route.destination} · effort ${p.effort} · call ${i + 1} of ${p.calls.length} · ${c.run_id}\n\n${c.prompt}`).join("\n\n────────\n\n"),
              )}</pre>`
            : ""
        }`;
    }
  }

  return `
    <section class="judge-strip" aria-label="Judge">
      <span class="exp-label">Judge</span>
      <div class="js-metrics">
      <div class="segmented" id="judge-metrics" role="tablist" aria-label="Metric">
        ${judgeMetrics(detail)
          .map(
            (m) =>
              `<button type="button" role="tab" data-metric="${escapeHtml(m.id)}" class="${m.id === metric.id ? "active" : ""}">${escapeHtml(m.name)}${m.id !== metric.id && latestJudgment(detail, m.id) ? `<span class="dot" title="judged"></span>` : ""}</button>`,
          )
          .join("")}
      </div>
      <button type="button" class="icon-btn" data-judge-act="add" title="Add a metric" aria-label="Add a metric">${ICONS.plus}</button>
      </div>
      <div class="js-right">
        ${status}
        <select class="select-input mono judge-model" id="judge-model" aria-label="Judge model">
          <option value="">${models.length ? "Judge model" : "Loading models..."}</option>
          ${models.map((m) => `<option value="${escapeHtml(m.id)}" ${m.id === ju.model ? "selected" : ""}>${escapeHtml(m.id)}</option>`).join("")}
        </select>
        <select class="select-input judge-thinking" id="judge-thinking" aria-label="Judge thinking">
          ${THINKING_OPTIONS.map((t) => `<option value="${t}" ${t === ju.thinking ? "selected" : ""}>${t ? `@${t}` : "default"}</option>`).join("")}
        </select>
        <button type="button" class="icon-btn ${running ? "spin" : ""}" data-judge-act="refresh" title="${j ? "Judge again (answers only, runs are not repeated)" : "Judge"}" aria-label="${j ? "Judge again" : "Judge"}" ${running || !ju.model ? "disabled" : ""}>${ICONS.reload}</button>
        ${j && !running ? `<button type="button" class="icon-btn ${ju.showJson ? "on" : ""}" data-judge-act="json" title="Structured data" aria-label="Structured data">${ICONS.json}</button>` : ""}
      </div>
      <div class="js-desc">${escapeHtml(metric.desc)}</div>
      ${
        ju.adding
          ? `<div class="js-new"><input type="text" class="text-input" id="judge-new-metric" placeholder="What should the judge check?" aria-label="New metric" /><button type="button" class="btn btn-sm" data-judge-act="add-save">Add</button></div>`
          : ""
      }
      ${confirmHtml}
    </section>
    ${ju.showJson && j && !running ? `<pre class="code-block json-block">${escapeHtml(JSON.stringify(j, null, 2))}</pre>` : ""}
  `;
}

function renderJudgePane(detail, run) {
  if (!canJudge(detail) || run.status !== "completed") return "";
  const res = judgeResultFor(detail, run.id);
  if (!res) return "";
  if (res.status === "queued" || res.status === "running") {
    return `<div class="judge-pane"><div class="judge-summary"><span class="jl">Judge</span><span class="muted">reading...</span></div></div>`;
  }
  if (res.status === "failed") {
    return `<div class="judge-pane"><div class="judge-summary"><span class="jl">Judge</span><span class="pane-error">${escapeHtml(res.error ?? "failed")}</span></div></div>`;
  }
  const ju = state.judgeUi;
  const open = ju.open[run.id] !== false;
  const findings = res.findings ?? [];
  return `
    <details class="judge-pane" data-jp="${escapeHtml(run.id)}" ${open ? "open" : ""}>
      <summary><span class="jl">Judge</span>${typeof res.rating === "number" ? `${res.rating}/5 · ` : ""}${escapeHtml(res.summary || "No summary.")}</summary>
      ${
        findings.length
          ? `<ul class="flist">${findings
              .map((f, i) => {
                const on = ju.finding && ju.finding.run === run.id && ju.finding.i === i;
                const sub = [
                  !f.quote_found && f.quote ? `<span class="flag">quote not in the answer${f.judge_said ? ` (judge said ${escapeHtml(VERDICT_LABEL[f.judge_said] ?? f.judge_said)})` : ""}</span>` : "",
                  f.note ? escapeHtml(f.note) : "",
                ]
                  .filter(Boolean)
                  .join(" ");
                return `<li><button type="button" data-finding="${escapeHtml(run.id)}|${i}" class="${on ? "on" : ""}">
                  <span class="st ${escapeHtml(f.verdict)}">${escapeHtml(VERDICT_LABEL[f.verdict] ?? f.verdict)}</span>
                  <span class="q">${f.part ? `<span class="muted part-name">${escapeHtml(f.part)} · </span>` : ""}${f.quote ? `“${escapeHtml(f.quote)}”` : `<span class="muted">no quote</span>`}</span>
                  ${sub ? `<span class="sub">${sub}</span>` : ""}
                </button></li>`;
              })
              .join("")}</ul>`
          : ""
      }
    </details>
  `;
}

// Judge quote ranges as offsets into the saved answer text.
function answerMarks(text, runId) {
  const detail = state.caseDetail;
  const res = detail ? judgeResultFor(detail, runId) : null;
  if (!res || res.status !== "done") return [];
  const sel = state.judgeUi.finding;
  const ranges = (res.findings ?? [])
    .map((f, i) => ({ f, i }))
    .filter(({ f }) => f.quote_found && typeof f.offset === "number" && typeof f.length === "number")
    .map(({ f, i }) => ({
      a: f.offset,
      b: f.offset + f.length,
      cls: `${f.verdict}${sel && sel.run === runId && sel.i === i ? " on" : ""}`,
      i,
    }))
    .sort((x, y) => x.a - y.a);
  const marks = [];
  let pos = 0;
  for (const g of ranges) {
    if (g.a < pos || g.b > text.length) continue;
    marks.push(g);
    pos = g.b;
  }
  return marks;
}

function highlightAnswer(text, runId) {
  let out = "";
  let pos = 0;
  for (const g of answerMarks(text, runId)) {
    out += escapeHtml(text.slice(pos, g.a));
    out += `<mark class="${escapeHtml(g.cls)}" data-mark="${g.i}">${escapeHtml(text.slice(g.a, g.b))}</mark>`;
    pos = g.b;
  }
  return out + escapeHtml(text.slice(pos));
}

function formatAnswer(text, runId) {
  return state.textFormat === "raw" ? highlightAnswer(text, runId) : renderMarkdown(text, answerMarks(text, runId));
}

// Answer text block: formatted Markdown by default, the saved bytes in Raw.
function answerBlock(detail, run, loadingLabel) {
  const key = `${detail.id}:${run.id}:output`;
  const has = state.textCache.has(key);
  const body = has ? formatAnswer(state.textCache.get(key), run.id) : escapeHtml(loadingLabel);
  return state.textFormat === "raw"
    ? `<pre class="text-output-view" data-lazy-text="output" data-run-id="${escapeHtml(run.id)}">${body}</pre>`
    : `<div class="md-view" data-lazy-text="output" data-run-id="${escapeHtml(run.id)}"><div class="md-body">${body}</div></div>`;
}

async function openJudgeConfirm(detail) {
  const ju = state.judgeUi;
  ju.confirm = true;
  ju.preview = null;
  ju.previewError = null;
  ju.showPayload = false;
  ju.evidenceOk = false;
  ju.loadingPreview = true;
  renderWorkspace();
  try {
    ju.preview = await fetchJson(`/api/cases/${encodeURIComponent(detail.id)}/judge/preview`, {
      method: "POST",
      body: JSON.stringify({ metric_id: currentMetric(detail).id, model: ju.model, thinking: ju.thinking }),
    });
  } catch (err) {
    ju.previewError = err instanceof Error ? err.message : String(err);
  }
  ju.loadingPreview = false;
  if (state.caseDetail?.id === detail.id) renderWorkspace();
}

async function refreshCaseDetail() {
  const caseId = state.selectedCaseId;
  const resp = await fetchJson(`/api/cases/${encodeURIComponent(caseId)}`);
  if (state.selectedCaseId !== caseId) return;
  state.caseDetail = resp.case;
  state.lastDetailJson = JSON.stringify(resp.case);
  renderWorkspace();
  schedulePoll();
}

function bindJudgeEvents(detail) {
  const ju = state.judgeUi;
  const strip = els.workspace.querySelector(".judge-strip");
  if (!strip) return;
  strip.querySelector("#judge-metrics")?.addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-metric]");
    if (!btn) return;
    ju.metricId = btn.getAttribute("data-metric");
    ju.confirm = false;
    ju.preview = null;
    ju.finding = null;
    renderWorkspace();
  });
  strip.querySelector("#judge-model")?.addEventListener("change", (e) => {
    ju.model = e.currentTarget.value;
    ju.confirm = false;
    ju.preview = null;
    renderWorkspace();
  });
  strip.querySelector("#judge-thinking")?.addEventListener("change", (e) => {
    ju.thinking = e.currentTarget.value;
    ju.confirm = false;
    ju.preview = null;
    renderWorkspace();
  });
  const newMetric = strip.querySelector("#judge-new-metric");
  strip.querySelector("#judge-ok")?.addEventListener("change", (e) => {
    ju.evidenceOk = e.currentTarget.checked;
    const send = strip.querySelector("[data-judge-act='send']");
    if (send) send.disabled = ju.sending || !ju.evidenceOk;
  });
  const saveMetric = async () => {
    const instruction = newMetric?.value.trim();
    if (!instruction) return;
    try {
      const created = await fetchJson(`/api/cases/${encodeURIComponent(detail.id)}/judge/metrics`, {
        method: "POST",
        body: JSON.stringify({ instruction }),
      });
      ju.adding = false;
      ju.metricId = created.id;
      ju.confirm = false;
      await refreshCaseDetail();
    } catch (err) {
      alert(err instanceof Error ? err.message : String(err));
    }
  };
  if (newMetric) {
    newMetric.focus();
    newMetric.addEventListener("keydown", (e) => {
      if (e.key === "Enter") saveMetric();
      if (e.key === "Escape") {
        ju.adding = false;
        renderWorkspace();
      }
    });
  }
  strip.addEventListener("click", async (e) => {
    const btn = e.target.closest("[data-judge-act]");
    if (!btn) return;
    const act = btn.getAttribute("data-judge-act");
    if (act === "refresh") {
      if (ju.confirm) {
        ju.confirm = false;
        renderWorkspace();
      } else {
        openJudgeConfirm(detail);
      }
    } else if (act === "cancel") {
      ju.confirm = false;
      ju.preview = null;
      renderWorkspace();
    } else if (act === "payload") {
      ju.showPayload = !ju.showPayload;
      renderWorkspace();
    } else if (act === "json") {
      ju.showJson = !ju.showJson;
      renderWorkspace();
    } else if (act === "add") {
      ju.adding = !ju.adding;
      renderWorkspace();
    } else if (act === "add-save") {
      saveMetric();
    } else if (act === "send" && ju.preview && ju.evidenceOk && !ju.sending) {
      ju.sending = true;
      renderWorkspace();
      try {
        await fetchJson(`/api/cases/${encodeURIComponent(detail.id)}/judge`, {
          method: "POST",
          body: JSON.stringify({
            metric_id: ju.preview.metric.id,
            model: ju.preview.model,
            thinking: ju.preview.thinking ?? "",
            payload_hash: ju.preview.payload_hash,
            confirm: true,
          }),
        });
        ju.confirm = false;
        ju.preview = null;
        ju.finding = null;
      } catch (err) {
        ju.previewError = err instanceof Error ? err.message : String(err);
        ju.preview = null;
      }
      ju.sending = false;
      await refreshCaseDetail();
    }
  });

  els.workspace.querySelectorAll("details[data-jp]").forEach((d) => {
    d.addEventListener("toggle", () => {
      ju.open[d.getAttribute("data-jp")] = d.open;
    });
  });
  els.workspace.querySelectorAll("[data-finding]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const [run, i] = btn.getAttribute("data-finding").split("|");
      const same = ju.finding && ju.finding.run === run && ju.finding.i === Number(i);
      ju.finding = same ? null : { run, i: Number(i) };
      renderWorkspace();
      document.querySelector(`[data-run-pane="${CSS.escape(run)}"] mark.on`)?.scrollIntoView({ block: "nearest" });
    });
  });
}

function runTitle(r) {
  return r.alias ? `${r.alias} · ${r.label}` : r.label;
}

function skillStatus(r) {
  if (r.evidence?.some((e) => e.skill === "mismatch")) return "Mismatch";
  return r.evidence?.length && r.evidence.every((e) => e.skill === "verified") ? "Verified" : "Unverified";
}

// What one captured request carried: a named level, or a Gemini token
// budget as sent (never turned into a level), else unknown.
function sentEffort(e) {
  if (e.effort) return e.effort;
  if (typeof e.thinking_budget === "number") return `budget ${e.thinking_budget.toLocaleString("en-US")} tokens`;
  return "unknown";
}

function effortSummary(r) {
  if (r.reference) return "not saved";
  const asked = r.thinking_requested
    ?? (r.thinking_source && r.thinking_source !== "requested" ? `${r.thinking_source}${r.thinking ? ` (${r.thinking})` : ""}` : r.thinking || "default");
  const engine = r.engine_thinking && r.engine_thinking !== (r.thinking_requested ?? r.thinking) ? ` → ${r.engine_thinking}` : "";
  const sent = [...new Set((r.evidence ?? []).map(sentEffort))];
  return `${asked}${engine} / ${sent.join(" → ") || "not captured"}`;
}

// Usage as the shared report counts it: fresh input (including cache
// writes), cache reads, and output, each unknown when not reported.
function tokensCell(r, finished) {
  const u = r.usage;
  if (u && typeof u.input === "number") {
    return `${formatTokens(u.input + (u.cache_write ?? 0))} / ${formatTokens(u.cache_read ?? 0)} / ${formatTokens(u.output ?? 0)}`;
  }
  if (r.timing?.tokens_in !== undefined) return `${formatTokens(r.timing.tokens_in)} / ? / ${formatTokens(r.timing.tokens_out)}`;
  return finished ? "?" : "...";
}

function costCell(r) {
  if (typeof r.timing?.cost_usd === "number") return `$${r.timing.cost_usd < 0.01 ? r.timing.cost_usd.toFixed(4) : r.timing.cost_usd.toFixed(3)}`;
  if (r.reference) return "-";
  const basis = r.cost_basis ?? "";
  return basis.startsWith("subscription") ? "subscription" : basis ? "unknown" : r.status === "completed" || r.status === "failed" ? "unknown" : "...";
}

function presetName(detail) {
  return PRESETS[detail.preset ?? detail.role]?.name ?? detail.role;
}

const RATING_BADGE = {
  pass: ` <span class="badge badge-picked" title="Your rating against the success criteria">meets</span>`,
  partial: ` <span class="badge badge-pending" title="Your rating against the success criteria">partly</span>`,
  fail: ` <span class="badge badge-error" title="Your rating against the success criteria">misses</span>`,
};

const FIDELITY_LABEL = { new: "New input", exact: "Exact replay", reconstructed: "Rebuilt replay", edited: "Edited replay" };

function retrySummary(r) {
  return [r.retries ? `${r.retries} provider retries` : "", ...(r.effort_retries ?? []).map((level) => `Retry at ${level}`)].filter(Boolean).join(" · ");
}

function blindHeader(detail) {
  const usable = detail.runs.filter((r) => r.has_artifact || r.has_output).length;
  const pages = detail.runs.some((r) => r.has_artifact);
  return `<section class="blind-strip">
    <div class="config-head"><h2>Blind review</h2>
      <div class="config-actions">
        ${detail.active ? `<button class="btn" id="cancel-experiment-btn">Cancel runs</button>` : `
          <button class="btn" id="reveal-btn">Reveal setups</button>
          ${usable ? `<button class="btn btn-primary" id="open-verdict-chip">${detail.verdict.winner ? `Picked: ${escapeHtml(detail.verdict.winner)}` : "Save verdict"}</button>` : ""}`}
      </div>
    </div>
    <details><summary>Shared task</summary><pre class="prompt-pre">${escapeHtml(detail.prompt)}</pre></details>
    ${detail.criteria ? `<details open><summary>Success criteria</summary><pre class="prompt-pre">${escapeHtml(detail.criteria)}</pre></details>` : ""}
    ${detail.active ? `<div role="status">Waiting for all ${detail.run_count} runs. Results appear together.</div>` : `
      <div class="blind-options">${detail.runs.map((r) => `<button class="btn" type="button" data-review-id="${r.id}" aria-pressed="${state.selectedRunIds.includes(r.id)}">${r.label}${detail.repeats > 1 ? ` · trial ${r.trial}` : ""}</button>`).join("")}
      <span>${pages ? "Static previews · scripts and network blocked" : "Names, models, and measurements hidden until you reveal"}</span></div>`}
  </section>`;
}

function renderWorkspace() {
  const detail = state.caseDetail;
  if (!detail) {
    renderEmptyState();
    return;
  }

  const { fixed, varied, variedKeys } = analyzeExperiment(detail);
  const blind = detail.blind;
  if (blind) state.outputMode = "rendered";
  const runs = detail.runs ?? [];
  const isExperiment = detail.kind === "experiment";
  const judgeCols = canJudge(detail) ? JUDGE_COLUMNS[currentMetric(detail).kind] : [];
  const isHtmlRole = isExperiment && detail.role === "html-artifact-specialist";
  const startsInFolder = !detail.task_kind || detail.task_kind === "role" || detail.tools?.mode === "run";
  if (isExperiment && startsInFolder) {
    const ws = detail.workspace;
    const isSnapshot = Boolean(ws?.scope_hash);
    fixed.push({
      key: "workspace",
      label: isSnapshot ? "workspace" : "root",
      value: isSnapshot
        ? `${ws.source_root.split("/").pop()} · ${ws.file_count} files · ${ws.scope_hash.slice(0, 8)} (snapshot)`
        : ws?.source_root
          ? `${ws.source_root.split("/").pop()} (your real folder${ws.sequential ? ", one trial at a time" : ""})`
          : ws?.mode === "trial-folder" ? "private per trial"
          : ws?.mode === "private-per-trial" ? "new empty folder per trial"
          : ws?.mode === "empty-folder"
            ? "none (empty folder)"
            : "none (prompt only)",
    });
  }
  if (isExperiment) {
    fixed.push({ key: "tools", label: "tools", value: detail.tool_profile?.label ?? "-" });
    if (detail.preset) fixed.unshift({ key: "preset", label: "start", value: `${presetName(detail)}${detail.source?.fidelity ? ` · ${FIDELITY_LABEL[detail.source.fidelity] ?? detail.source.fidelity}` : ""}` });
    if (detail.repeats > 1) fixed.push({ key: "repeats", label: "runs per setup", value: String(detail.repeats) });
  }
  const selectedRuns = state.selectedRunIds
    .map((id) => runs.find((r) => r.id === id))
    .filter(Boolean);

  // Fastest run elapsed time for compact delta comparison
  const timedMs = runs
    .map((r) => r.timing?.total_ms)
    .filter((n) => typeof n === "number" && Number.isFinite(n));
  const minMs = timedMs.length >= 2 ? Math.min(...timedMs) : null;

  const fixedChips = fixed
    .map((f) => `<span class="fact-chip">${escapeHtml(f.label)}: ${escapeHtml(f.value)}</span>`)
    .join("");

  const variedChips = varied
    .map(
      (v) =>
        `<span class="fact-chip varied">${escapeHtml(v.label)}: ${escapeHtml(v.values.join(" vs "))}</span>`,
    )
    .join("");

  const verdict = detail.verdict;
  const winnerLabel =
    verdict.winner === "tie"
      ? "Tie"
      : runs.find((r) => r.id === verdict.winner)?.alias ?? runs.find((r) => r.id === verdict.winner)?.label ?? verdict.winner;
  const verdictChipHtml =
    verdict.status === "pending"
      ? `<button type="button" class="verdict-chip-btn" id="open-verdict-chip"><span class="badge badge-pending">Undecided</span></button>`
      : `<button type="button" class="verdict-chip-btn" id="open-verdict-chip" title="${escapeHtml(verdict.summary)}"><span class="badge ${verdict.winner === "tie" ? "badge-tie" : "badge-picked"}">${escapeHtml(winnerLabel)}</span><span class="verdict-chip-text">${escapeHtml(verdict.summary || "Verdict")}</span></button>`;

  const runsRowsHtml = runs
    .map((r) => {
      const selIdx = state.selectedRunIds.indexOf(r.id);
      const isSelected = selIdx !== -1;
      const slotMark = isSelected ? r.alias || (selIdx === 0 ? "A" : "B") : "";
      const isWinner = verdict.winner === r.id;
      const modelStr = `${shortModel(r.model)}${r.thinking ? ` @${r.thinking}` : ""}${r.fast ? " @fast" : ""}`;
      const variedVal = getRunVariedSummary(r, variedKeys, detail);
      const elapsed = formatMs(r.timing?.total_ms);
      const ttft = r.timing?.ttft_ms !== undefined ? formatMs(r.timing.ttft_ms) : "-";

      let deltaHtml = "";
      if (minMs !== null && typeof r.timing?.total_ms === "number") {
        const diff = r.timing.total_ms - minMs;
        if (diff === 0) {
          deltaHtml = ` <span class="delta-faster">fastest</span>`;
        } else {
          deltaHtml = ` <span class="delta-slower">+${formatMs(diff)}</span>`;
        }
      }

      const resultBadges = [
        r.has_artifact ? `<span class="badge badge-kind">HTML</span>` : "",
        r.has_output ? `<span class="badge badge-kind">Text</span>` : "",
      ]
        .filter(Boolean)
        .join(" ");

      if (isExperiment) {
        const statusCls =
          r.status === "completed" ? "badge-picked" : r.status === "failed" ? "badge-error" : "badge-pending";
        const finished = r.status === "completed" || r.status === "failed" || r.status === "canceled";
        const tokens = tokensCell(r, finished);
        const native = String(detail.tool_profile?.id ?? "").startsWith("zdx-native-");
        const readsCell = native
          ? `${r.files_read?.length ?? 0}${r.bash_commands ? `<span class="muted" title="${r.bash_commands} bash call${r.bash_commands > 1 ? "s" : ""}; their reads are not tracked"> +?</span>` : ""}`
          : detail.workspace?.source_root
            ? String(r.files_read?.length ?? 0)
            : "-";
        const toolsCell = native ? (r.steps !== undefined ? String(r.steps) : finished ? "?" : "...") : r.steps !== undefined ? String(r.steps) : "-";
        return `
          <tr class="${isSelected ? "selected-row" : ""}" data-run-row="${escapeHtml(r.id)}">
            <td><span class="slot-pill ${isSelected ? "active" : ""}">${slotMark || "+"}</span></td>
            <td><strong>${escapeHtml(runTitle(r))}</strong>${isWinner ? ` <span class="badge badge-picked">picked</span>` : ""}${r.reference ? ` <span class="badge badge-kind" title="The replayed turn's saved answer. Nothing was sent.">saved answer</span>` : ""}${r.fidelity && detail.source?.fidelity && r.fidelity !== detail.source.fidelity ? `<span class="cx-fid cx-fid-${escapeHtml(r.fidelity)} cx-run-fid" title="This setup changed the replayed input's wording.">${escapeHtml(r.fidelity)}</span>` : ""}${RATING_BADGE[verdict.ratings?.[r.id]?.label] ?? ""}</td>
            <td class="mono">${escapeHtml(r.model)}</td>
            <td class="mono">${escapeHtml(effortSummary(r))}${retrySummary(r) ? `<br><span class="warn">${escapeHtml(retrySummary(r))}</span>` : ""}</td>
            ${detail.html_skill ? `<td>${escapeHtml(instructionLabel(detail, r))} · <span class="${skillStatus(r) === "Verified" ? "verified" : "warn"}">${skillStatus(r)}</span></td>` : ""}
            <td><span class="badge ${statusCls}" title="${escapeHtml(r.error ?? "")}">${escapeHtml(r.status ?? "-")}</span></td>
            <td class="mono"><strong>${escapeHtml(r.status === "completed" || r.status === "failed" || r.status === "canceled" ? elapsed : "...")}</strong>${r.status === "completed" ? deltaHtml : ""}</td>
            <td class="mono">${escapeHtml(r.reference ? "-" : ttft)}</td>
            <td class="mono">${escapeHtml(r.reference ? "-" : tokens)}</td>
            <td class="mono" title="${escapeHtml(r.cost_basis ?? "")}">${escapeHtml(costCell(r))}</td>
            <td class="mono">${toolsCell}</td>
            <td class="mono">${readsCell}</td>
            ${isHtmlRole ? `<td>${artifactCell(r)}</td>` : ""}
            ${judgeCols.map((c, i) => `<td class="${i === 0 ? "j1" : ""}">${judgeCell(c, judgeResultFor(detail, r.id))}</td>`).join("")}
          </tr>
        `;
      }

      return `
        <tr class="${isSelected ? "selected-row" : ""}" data-run-row="${escapeHtml(r.id)}">
          <td><span class="slot-pill ${isSelected ? "active" : ""}">${slotMark || "+"}</span></td>
          <td>
            <strong>${escapeHtml(r.label)}</strong>
            ${isWinner ? ` <span class="badge badge-picked">picked</span>` : ""}
          </td>
          <td class="varied-val">${escapeHtml(variedVal)}</td>
          <td class="mono">${escapeHtml(modelStr)}</td>
          <td class="mono"><strong>${escapeHtml(elapsed)}</strong>${deltaHtml}</td>
          <td class="mono">${escapeHtml(ttft)}</td>
          <td>${resultBadges || "-"}</td>
        </tr>
      `;
    })
    .join("");

  const hasAnyHtml = selectedRuns.some((r) => r.has_artifact) || (isExperiment && detail.role === "html-artifact-specialist");
  const hasAnyText = selectedRuns.some((r) => r.has_output);
  const showsAnswerText =
    state.outputMode === "text"
      ? hasAnyText
      : state.outputMode === "rendered" && selectedRuns.some((r) => !r.has_artifact && r.has_output);
  const variedColHeading = varied.length === 1 ? varied[0].label : "Varied";

  els.workspace.innerHTML = blind ? blindHeader(detail) : `
    <section class="exp-strip" aria-label="Experiment summary">
      <div class="exp-facts">
        ${
          fixedChips
            ? `<div class="exp-group"><span class="exp-label">Fixed</span>${fixedChips}</div>`
            : ""
        }
        ${
          variedChips
            ? `<div class="exp-group"><span class="exp-label">Varied</span>${variedChips}</div>`
            : ""
        }
      </div>
      <div class="exp-actions">
        ${detail.configurations && !detail.active ? `<button type="button" class="btn btn-sm" id="edit-again">Edit &amp; rerun</button>` : ""}
        ${detail.active ? `<button type="button" class="btn btn-sm" id="cancel-experiment-btn">Cancel runs</button>` : ""}
        ${verdictChipHtml}
      </div>
    </section>

    ${detail.criteria ? `<details class="criteria-strip"><summary><span class="exp-label">Success criteria</span> ${escapeHtml(detail.criteria.split("\n")[0].slice(0, 140))}</summary><pre class="prompt-pre">${escapeHtml(detail.criteria)}</pre></details>` : ""}
    ${canJudge(detail) ? renderJudgeStrip(detail) : ""}

    <section class="runs-card" aria-label="Runs">
      <div class="runs-scroll" tabindex="0" aria-label="Runs table, scrolls sideways">
      <table class="runs-table">
        <thead>
          ${
            isExperiment
              ? `<tr>
            <th style="width:36px">View</th>
            <th>Run</th>
            <th>Model / account</th>
            <th title="The requested level (or the default it used), then the level ZDX runs it at, then the effort in captured requests. Provider internals are unknown.">Effort: requested / sent</th>
            ${detail.html_skill ? "<th>Instructions</th>" : ""}
            <th>Status</th>
            <th>Elapsed</th>
            <th title="Time to the first token of the first request">TTFT</th>
            <th title="Fresh input (including cache writes) / cache reads / output, as the provider reported them. ? when not reported.">Tokens in / cached / out</th>
            <th title="List-price estimate from the model registry. Subscription routes and unpriced models stay unknown.">Cost</th>
            <th title="Tool calls">Tools</th>
            <th title="Files opened with the read tool">Files read</th>
            ${isHtmlRole ? `<th>Output</th>` : ""}
            ${judgeCols.map((c, i) => `<th class="j ${i === 0 ? "j1" : ""}">${escapeHtml(c.h)}</th>`).join("")}
          </tr>`
              : `<tr>
            <th style="width:36px">View</th>
            <th>Run</th>
            <th>${escapeHtml(variedColHeading)}</th>
            <th>Model</th>
            <th>Elapsed</th>
            <th>TTFT</th>
            <th>Result</th>
          </tr>`
          }
        </thead>
        <tbody>
          ${runsRowsHtml}
        </tbody>
      </table>
      </div>
      <button type="button" class="runs-more hidden" data-runs-more></button>
    </section>

  `;
  if (!blind || !detail.active) els.workspace.insertAdjacentHTML("beforeend", `
    <section class="stage-toolbar" aria-label="Output controls">
      <div class="stage-toolbar-left">
        <span class="stage-caption">
          ${
            selectedRuns.length === 2
              ? `Comparing ${escapeHtml(selectedRuns[0].label)} & ${escapeHtml(selectedRuns[1].label)}`
              : selectedRuns.length === 1
                ? `Inspecting ${escapeHtml(selectedRuns[0].label)}`
                : "Select a run above"
          }
        </span>
        <div class="segmented" id="output-mode-group">
          ${hasAnyHtml && !blind ? `<button type="button" data-mode="rendered" class="${state.outputMode === "rendered" ? "active" : ""}">Rendered</button>` : ""}
          ${hasAnyHtml && !blind ? `<button type="button" data-mode="source" class="${state.outputMode === "source" ? "active" : ""}">HTML</button>` : ""}
          ${hasAnyText ? `<button type="button" data-mode="text" class="${state.outputMode === "text" ? "active" : ""}">Text</button>` : ""}
        </div>
        ${
          showsAnswerText
            ? `<div class="segmented" id="text-format-group" aria-label="Answer format">
                <button type="button" data-format="md" class="${state.textFormat === "md" ? "active" : ""}">Formatted</button>
                <button type="button" data-format="raw" class="${state.textFormat === "raw" ? "active" : ""}">Raw</button>
              </div>`
            : ""
        }
      </div>

      ${
        hasAnyHtml && state.outputMode === "rendered"
          ? `
        <div class="stage-toolbar-right">
          <div class="segmented" id="preset-group" aria-label="Viewport width">
            ${VIEWPORT_PRESETS.map(
              (p) =>
                `<button type="button" data-preset="${p.id}" class="${state.viewport.preset === p.id ? "active" : ""}" title="${p.width} x ${p.height}">${p.label}</button>`,
            ).join("")}
          </div>
          <div class="segmented" id="scale-group" aria-label="Scale">
            <button type="button" data-scale="fit" class="${state.scaleMode === "fit" ? "active" : ""}">Fit</button>
            <button type="button" data-scale="actual" class="${state.scaleMode === "actual" ? "active" : ""}">100%</button>
          </div>
        </div>
      `
          : ""
      }
    </section>

    <section class="compare-grid ${selectedRuns.length <= 1 ? "single" : ""}">
      ${selectedRuns.map((r) => renderRunPane(detail, r, variedKeys)).join("")}
    </section>

    ${!blind && isExperiment && runs.length > 1 ? renderReadsMatrix(runs) : ""}
  `);

  document.getElementById("edit-again")?.addEventListener("click", () => editAgain(detail));
  els.workspace.querySelectorAll("[data-review-id]").forEach((btn) => {
    btn.onclick = () => toggleRunSelection(btn.dataset.reviewId);
  });
  document.getElementById("reveal-btn")?.addEventListener("click", async (e) => {
    const btn = e.currentTarget;
    btn.disabled = true;
    const chosen = state.selectedRunIds;
    try {
      await fetchJson(`/api/cases/${encodeURIComponent(detail.id)}/reveal`, { method: "POST", body: "{}" });
      await loadAll(true);
      if (state.caseDetail?.id !== detail.id) return;
      state.selectedRunIds = chosen.map((id) => state.caseDetail.runs.find((r) => r.alias === id)?.id).filter(Boolean);
      renderWorkspace();
    } catch (err) {
      btn.disabled = false;
      btn.textContent = err.message;
    }
  });

  bindJudgeEvents(detail);

  document.getElementById("cancel-experiment-btn")?.addEventListener("click", async (e) => {
    e.currentTarget.disabled = true;
    try {
      await fetchJson(`/api/experiments/${encodeURIComponent(detail.id)}/cancel`, {
        method: "POST",
        body: "{}",
      });
    } catch {
      // the next poll shows the real state
    }
  });

  document.getElementById("open-verdict-chip")?.addEventListener("click", () => {
    setDrawer("verdict");
  });

  els.workspace.querySelectorAll("tr[data-run-row]").forEach((row) => {
    row.addEventListener("click", () => {
      const id = row.getAttribute("data-run-row");
      if (id) toggleRunSelection(id);
    });
  });

  document.getElementById("text-format-group")?.addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-format]");
    if (!btn) return;
    state.textFormat = btn.getAttribute("data-format");
    renderWorkspace();
  });

  els.workspace.querySelectorAll("[data-requests-run]").forEach((btn) => {
    btn.addEventListener("click", () => openRequests(btn.getAttribute("data-requests-run")));
  });

  els.workspace.querySelectorAll("[data-copy-run]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const runId = btn.getAttribute("data-copy-run");
      const key = `${detail.id}:${runId}:output`;
      try {
        let text = state.textCache.get(key);
        if (text === undefined) {
          const res = await localRequest(`/api/cases/${encodeURIComponent(detail.id)}/runs/${encodeURIComponent(runId)}/output`);
          text = await res.text();
        }
        await navigator.clipboard.writeText(text);
        btn.textContent = "Copied";
      } catch {
        btn.textContent = "Copy failed";
      }
      setTimeout(() => (btn.textContent = "Copy"), 1400);
    });
  });

  document.getElementById("output-mode-group")?.addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-mode]");
    if (!btn) return;
    state.outputMode = btn.getAttribute("data-mode");
    renderWorkspace();
  });

  document.getElementById("preset-group")?.addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-preset]");
    if (!btn) return;
    const preset = VIEWPORT_PRESETS.find((p) => p.id === btn.getAttribute("data-preset"));
    if (!preset) return;
    state.viewport = { width: preset.width, height: preset.height, preset: preset.id };
    renderWorkspace();
  });

  document.getElementById("scale-group")?.addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-scale]");
    if (!btn) return;
    state.scaleMode = btn.getAttribute("data-scale");
    renderWorkspace();
  });

  els.workspace.querySelectorAll("[data-focus-run]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const id = btn.getAttribute("data-focus-run");
      if (state.selectedRunIds.length === 1 && runs.length >= 2) {
        const other = runs.find((r) => r.id !== id);
        state.selectedRunIds = other ? [id, other.id] : [id];
      } else {
        state.selectedRunIds = [id];
      }
      renderWorkspace();
    });
  });

  requestAnimationFrame(applySynchronizedViewportScale);
  bindRunsScroll();
  if (detail.legacy) {
    for (const el of els.workspace.querySelectorAll("[data-judge-act='refresh'],[data-judge-act='add'],#reveal-btn,#cancel-experiment-btn")) el.disabled = true;
  }
  hydrateLazyText(detail.id);
}

function renderDetailsDrawer() {
  const detail = state.caseDetail;
  if (!detail) {
    els.detailsBody.innerHTML = `<div style="color:var(--ink-muted)">No case selected.</div>`;
    return;
  }

  const runsHtml = detail.runs
    .map((r) => {
      const chips = [
        r.model,
        r.thinking ? `@${r.thinking}` : null,
        r.fast ? "@fast" : null,
        r.subagent ? `+${r.subagent}` : null,
        ...Object.entries(r.settings ?? {}).map(([k, v]) => `${k}=${v}`),
        r.thread_ref ? `thread:${r.thread_ref}` : null,
      ].filter(Boolean);

      const timingBits = [
        r.timing?.total_ms !== undefined ? `elapsed ${formatMs(r.timing.total_ms)}` : null,
        r.timing?.ttft_ms !== undefined ? `ttft ${formatMs(r.timing.ttft_ms)}` : null,
        r.timing?.tokens_in !== undefined || r.timing?.tokens_out !== undefined
          ? `tok ${r.timing.tokens_in ?? "-"} / ${r.timing.tokens_out ?? "-"}`
          : null,
      ].filter(Boolean);

      return `
        <div class="detail-box">
          <strong>${escapeHtml(runTitle(r))}</strong>
          <div class="meta-chips">
            ${chips.map((c) => `<span class="meta-chip">${escapeHtml(c)}</span>`).join("")}
          </div>
          ${timingBits.length ? `<div class="mono" style="font-size:11.5px;color:var(--ink-secondary)">${escapeHtml(timingBits.join(" · "))}</div>` : ""}
          ${detail.kind === "experiment" ? `<div>Effort requested / sent: ${escapeHtml(effortSummary(r))}. Provider retries: ${r.retries ?? "unknown"}. ${r.effort_retries?.length ? `Retried at ${escapeHtml(r.effort_retries.join(", "))}.` : ""}</div>` : ""}
          ${detail.kind === "experiment" && !r.reference ? `<div>Cost: ${escapeHtml(costCell(r))} (${escapeHtml(r.cost_basis ?? "unknown")}).${r.usage ? ` Input ${r.usage.input ?? 0}, cache read ${r.usage.cache_read ?? 0}, cache write ${r.usage.cache_write ?? 0}, output ${r.usage.output ?? 0} tokens${typeof r.usage.requests === "number" ? ` over ${r.usage.requests} request${r.usage.requests === 1 ? "" : "s"}` : ""}.` : ""}</div>` : ""}
          ${r.route ? `<div>Sent to <span class="mono">${escapeHtml(r.route.model)}</span> at <span class="mono">${escapeHtml(r.route.destination)}</span>, as reviewed.</div>` : ""}
          ${r.reference ? `<div>The replayed run's saved answer. Its timing, tokens, and effort were not saved. ${r.original_input === "saved" ? "The judge reads it against the input it replied to, saved at import, not the current task." : "The input it replied to was not saved, so the judge skips it."}</div>` : ""}
          ${detail.html_skill ? `<details><summary>Intended instructions · ${skillStatus(r)}</summary><pre class="prompt-pre">${escapeHtml(detail.configurations?.[r.config - 1]?.instructions)}</pre></details>` : ""}
          ${r.evidence?.length ? `<details><summary>Outgoing evidence · ${r.evidence.length} calls</summary><pre class="prompt-pre">${escapeHtml(JSON.stringify(r.evidence, null, 2))}</pre></details>` : ""}
          ${r.notes ? `<div style="font-size:12px;color:var(--ink-secondary)">${escapeHtml(r.notes)}</div>` : ""}
        </div>
      `;
    })
    .join("");

  const src = detail.source;
  els.detailsBody.innerHTML = `
    ${detail.preset ? `<section class="detail-section">
      <h3 class="detail-heading">Starting point</h3>
      <div class="meta-chips"><span class="meta-chip">${escapeHtml(presetName(detail))}</span>
        ${src?.fidelity ? `<span class="meta-chip">${escapeHtml(FIDELITY_LABEL[src.fidelity] ?? src.fidelity)}</span>` : ""}
        ${detail.tools ? `<span class="meta-chip">tools ${escapeHtml(detail.tools.mode)}${detail.tools.names?.length ? `: ${escapeHtml(detail.tools.names.join(", "))}` : ""}</span>` : ""}
        ${src?.thread_id ? `<span class="meta-chip">thread:${escapeHtml(src.thread_id)}</span>` : ""}</div>
      ${src?.notes?.length ? `<ul class="review-notes">${src.notes.map((n) => `<li>${escapeHtml(n)}</li>`).join("")}</ul>` : ""}
      ${detail.criteria ? `<div class="detail-heading">Success criteria</div><pre class="prompt-pre">${escapeHtml(detail.criteria)}</pre>` : ""}
    </section>` : ""}
    <section class="detail-section">
      <h3 class="detail-heading">Prompt</h3>
      <pre class="prompt-pre">${escapeHtml(detail.prompt || "No prompt recorded.")}</pre>
    </section>

    <section class="detail-section">
      <h3 class="detail-heading">Run Configuration &amp; Notes</h3>
      ${detail.zdx_version ? `<div class="mono">${escapeHtml(detail.zdx_version)}</div><div>Sent effort comes from captured requests, not provider internals.</div>` : ""}
      ${detail.html_skill ? `<div>Verified means every captured request contained the exact skill file at its trial path. Without capture, the instructions are unverified.</div>` : ""}
      ${runsHtml}
    </section>

    <section class="detail-section">
      <h3 class="detail-heading">Custom Viewport</h3>
      <div class="dim-row">
        <input type="number" class="dim-input" id="detail-vp-w" min="240" max="2560" step="10" value="${state.viewport.width}" aria-label="Viewport width" />
        <span class="mono">x</span>
        <input type="number" class="dim-input" id="detail-vp-h" min="240" max="2560" step="10" value="${state.viewport.height}" aria-label="Viewport height" />
        <button type="button" class="btn btn-sm" id="apply-vp-btn">Apply</button>
      </div>
    </section>

    <section class="detail-section">
      <h3 class="detail-heading">Case Record</h3>
      <div class="meta-chips">
        <span class="meta-chip">role:${escapeHtml(detail.role)}</span>
        ${detail.created_at ? `<span class="meta-chip">created:${escapeHtml(detail.created_at)}</span>` : ""}
        ${detail.thread_ref ? `<span class="meta-chip">thread:${escapeHtml(detail.thread_ref)}</span>` : ""}
        ${detail.tags.map((t) => `<span class="meta-chip">#${escapeHtml(t)}</span>`).join("")}
      </div>
      ${
        detail.kind === "experiment"
          ? `<div class="detail-box">
              <div class="mono" style="font-size:11.5px">tools: ${escapeHtml(detail.tool_profile?.label ?? "-")} (${escapeHtml((detail.tool_profile?.tools ?? []).join(", ") || "none")})</div>
              <div class="mono" style="font-size:11.5px">zdx flags: ${escapeHtml((detail.tool_profile?.zdx_flags ?? []).join(" "))}</div>
              <div class="mono" style="font-size:11.5px">read tracking: ${escapeHtml(detail.tool_profile?.read_tracking ?? "-")}</div>
              ${detail.tool_profile?.context ? `<div class="mono" style="font-size:11.5px">context: ${escapeHtml(detail.tool_profile.context)}</div>` : ""}
              <div class="mono" style="font-size:11.5px">request capture: ${escapeHtml(!detail.request_capture ? "not recorded" : detail.request_capture.removed_at ? "removed" : detail.request_capture.enabled ? "on (Requests button on each run)" : "off")}</div>
              ${
                detail.workspace?.scope_hash
                  ? `<div class="mono" style="font-size:11.5px">source: ${escapeHtml(detail.workspace.source_root)}</div>
                     <div class="mono" style="font-size:11.5px">snapshot: ${escapeHtml(detail.workspace.snapshot_dir)} · ${detail.workspace.file_count} files · ${formatBytes(detail.workspace.total_bytes)} · ${escapeHtml(detail.workspace.scope_hash.slice(0, 16))}</div>
                     <div class="mono" style="font-size:11.5px">excluded: ${escapeHtml(Object.entries(detail.workspace.excluded ?? {}).map(([k, v]) => `${k} ${v}`).join(", "))}</div>`
                  : detail.workspace?.source_root
                    ? `<div class="mono" style="font-size:11.5px">root (start folder, not a sandbox): ${escapeHtml(detail.workspace.source_root)}</div>`
                    : detail.workspace?.mode === "trial-folder" ? "<div>Private folder per run, not a sandbox.</div>"
                    : detail.workspace?.mode === "empty-folder"
                      ? `<div class="mono" style="font-size:11.5px">root: none (started in an empty folder)</div>`
                      : `<div class="mono" style="font-size:11.5px">workspace: none (prompt only)</div>`
              }
              ${detail.runs.some((r) => r.thinking_source === "role default") ? `<div class="mono" style="font-size:11.5px">Default means no explicit reasoning level was requested.</div>` : ""}
            </div>`
          : ""
      }
      <div class="mono" style="font-size:11px;color:var(--ink-muted)">
        ${detail.legacy ? "Original case · read only" : `Files: ~/.zdx-eval/cases/${escapeHtml(detail.id)}`}
      </div>
      <div class="mono" style="font-size:11px;color:var(--ok)">
        Preview isolation: sandbox="" · no scripts · no external network · 127.0.0.1 only
      </div>
    </section>
  `;

  document.getElementById("apply-vp-btn")?.addEventListener("click", () => {
    const w = Math.max(
      240,
      Math.min(2560, Number(document.getElementById("detail-vp-w")?.value) || state.viewport.width),
    );
    const h = Math.max(
      240,
      Math.min(2560, Number(document.getElementById("detail-vp-h")?.value) || state.viewport.height),
    );
    state.viewport = { width: w, height: h, preset: "custom" };
    renderWorkspace();
  });
}

function renderVerdictDrawer() {
  const detail = state.caseDetail;
  if (!detail) {
    els.verdictBody.innerHTML = `<div style="color:var(--ink-muted)">No case selected.</div>`;
    return;
  }

  const verdict = detail.verdict;
  if (detail.legacy) {
    els.verdictBody.innerHTML = `<p>Original verdict · read only</p><pre class="prompt-pre">${escapeHtml(JSON.stringify(verdict, null, 2))}</pre>`;
    return;
  }
  const rateable = detail.runs.filter((r) => r.status === "completed" && (r.has_output || r.has_artifact));
  const ratings = verdict.ratings ?? {};
  els.verdictBody.innerHTML = `
    <form class="detail-section" id="verdict-form">
      ${detail.criteria ? `<div class="verdict-criteria"><div class="detail-heading">Success criteria</div><pre class="prompt-pre">${escapeHtml(detail.criteria)}</pre></div>` : ""}
      ${rateable.length ? `<fieldset class="verdict-ratings"><legend>${detail.criteria ? "Does each result meet them?" : "Rate each result (optional)"}</legend>
        ${rateable.map((r) => `<div class="rating-row">
          <span class="rating-name">${escapeHtml(runTitle(r))}</span>
          <div class="segmented" role="radiogroup" aria-label="Rating for ${escapeHtml(r.label)}">
            ${[["", "–"], ["pass", "Meets"], ["partial", "Partly"], ["fail", "Misses"]].map(([v, l]) => `<button type="button" role="radio" data-rate="${escapeHtml(r.id)}" data-value="${v}" aria-checked="${(ratings[r.id]?.label ?? "") === v}" class="${(ratings[r.id]?.label ?? "") === v ? "active" : ""}">${l}</button>`).join("")}
          </div>
          <input class="text-input" data-rate-note="${escapeHtml(r.id)}" placeholder="Why (optional)" value="${escapeHtml(ratings[r.id]?.notes ?? "")}" aria-label="Note for ${escapeHtml(r.label)}">
        </div>`).join("")}</fieldset>` : ""}
      <label class="field-label">
        Preferred run (optional)
        <select class="select-input" name="winner">
          <option value="">Undecided</option>
          <option value="tie" ${verdict.winner === "tie" ? "selected" : ""}>Tie</option>
          ${detail.runs
            .map(
              (r) =>
                `<option value="${escapeHtml(r.id)}" ${detail.blind && !(r.has_artifact || r.has_output) ? "disabled" : ""} ${verdict.winner === r.id ? "selected" : ""}>${escapeHtml(runTitle(r))}</option>`,
            )
            .join("")}
        </select>
      </label>

      <label class="field-label">
        Notes
        <textarea class="textarea-input" name="summary" placeholder="Short note on what worked or failed...">${escapeHtml(verdict.summary ?? "")}</textarea>
      </label>

      ${
        verdict.updated_at
          ? `<div class="mono" style="font-size:11px;color:var(--ink-muted)">Last updated: ${escapeHtml(verdict.updated_at)}</div>`
          : ""
      }

      <div style="display:flex;gap:8px;justify-content:flex-end">
        <button type="button" class="btn btn-sm" id="cancel-verdict-btn">Cancel</button>
        <button type="submit" class="btn btn-primary btn-sm">Save verdict</button>
      </div>
    </form>
  `;

  const draft = structuredClone(ratings);
  els.verdictBody.querySelectorAll("[data-rate]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const id = btn.dataset.rate;
      draft[id] = { ...draft[id], label: btn.dataset.value || undefined };
      btn.parentElement.querySelectorAll("button").forEach((b) => {
        b.classList.toggle("active", b === btn);
        b.setAttribute("aria-checked", String(b === btn));
      });
    });
  });
  els.verdictBody.querySelectorAll("[data-rate-note]").forEach((input) => {
    input.addEventListener("input", () => {
      draft[input.dataset.rateNote] = { ...draft[input.dataset.rateNote], notes: input.value };
    });
  });
  document.getElementById("cancel-verdict-btn")?.addEventListener("click", () => setDrawer(null));
  document.getElementById("verdict-form")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const fd = new FormData(e.currentTarget);
    const winnerRaw = String(fd.get("winner") ?? "").trim();
    const summary = String(fd.get("summary") ?? "").trim();
    await fetchJson(`/api/cases/${encodeURIComponent(detail.id)}/verdict`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        winner: winnerRaw || null,
        summary,
        ratings: Object.fromEntries(Object.entries(draft).filter(([, r]) => r && (r.label || r.notes?.trim()))),
      }),
    });
    setDrawer(null);
    await loadAll(true);
  });
}

function fmtBytes(n) {
  if (typeof n !== "number") return "?";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

async function openRequests(runId) {
  const detail = state.caseDetail;
  if (!detail) return;
  state.reqUi = { caseId: detail.id, runId, summary: null, callIndex: null, call: null, loading: true, error: null, showRaw: false };
  setDrawer("requests");
  renderRequests();
  try {
    const summary = await fetchJson(`/api/cases/${encodeURIComponent(detail.id)}/runs/${encodeURIComponent(runId)}/requests`);
    if (state.reqUi?.runId !== runId) return;
    state.reqUi.summary = summary;
    state.reqUi.loading = false;
    if (summary.calls.length) await selectRequestCall(summary.calls.length - 1);
    else renderRequests();
  } catch (err) {
    state.reqUi.loading = false;
    state.reqUi.error = err instanceof Error ? err.message : String(err);
    renderRequests();
  }
}

async function selectRequestCall(index) {
  const ru = state.reqUi;
  ru.callIndex = index;
  ru.call = null;
  ru.showRaw = false;
  renderRequests();
  try {
    const call = await fetchJson(`/api/cases/${encodeURIComponent(ru.caseId)}/runs/${encodeURIComponent(ru.runId)}/requests/${index}`);
    if (state.reqUi !== ru || ru.callIndex !== index) return;
    ru.call = call;
  } catch (err) {
    ru.error = err instanceof Error ? err.message : String(err);
  }
  renderRequests();
}

function captureStateText(summary) {
  const t = summary.trace ?? {};
  switch (summary.state) {
    case "not-recorded":
      return "No capture for this case. It predates request capture.";
    case "off":
      return "Capture was off when this experiment was launched. Launch a new run with “Save what ZDX sends” to see requests.";
    case "removed":
      return `Capture was removed${t.removed_at ? ` on ${new Date(t.removed_at).toLocaleString()}` : ""}. The results, judgments, and verdict are kept.`;
    case "pending":
      return "Run still in progress. Open again when it finishes.";
    case "unsupported-route":
      return `ZDX does not trace the ${summary.provider ?? "selected"} route, so nothing was captured.`;
    case "empty":
      return "Capture was on, but ZDX wrote no request files for this run (route not traced, or capture failed).";
    default:
      return null;
  }
}

function renderRequestMessage(m, n) {
  const blocks = m.blocks.length
    ? m.blocks
        .map((b) => {
          const head =
            b.kind === "tool_call"
              ? `<span class="rq-kind call">tool call</span> <span class="mono">${escapeHtml(b.label ?? "")}</span>`
              : b.kind === "tool_result"
                ? `<span class="rq-kind result">tool result</span> <span class="mono muted">${escapeHtml(b.label ?? "")}</span>`
                : b.kind === "other"
                  ? `<span class="rq-kind">${escapeHtml(b.label ?? "block")}</span>`
                  : "";
          return `${head ? `<div class="rq-block-head">${head}</div>` : ""}<pre class="rq-pre">${escapeHtml(b.text)}</pre>`;
        })
        .join("")
    : `<div class="muted">Empty content.</div>`;
  return `<div class="rq-msg"><div class="rq-role">${n}. ${escapeHtml(m.role)}</div>${blocks}</div>`;
}

function renderRequests() {
  const ru = state.reqUi;
  if (!ru) return;
  const detail = state.caseDetail;
  const run = detail?.runs.find((r) => r.id === ru.runId);
  els.requestsTitle.textContent = `What ZDX sent · ${run?.label ?? ru.runId}`;
  if (ru.loading) {
    els.requestsBody.innerHTML = `<div class="muted">Loading...</div>`;
    return;
  }
  if (ru.error && !ru.summary) {
    els.requestsBody.innerHTML = `<div class="pane-error">${escapeHtml(ru.error)}</div>`;
    return;
  }
  const s = ru.summary;
  const stateText = captureStateText(s);
  const canRemove = !detail?.legacy && s.capture?.enabled === true && !s.capture?.removed_at;
  const removeBtn = canRemove
    ? `<div class="rq-remove"><button type="button" class="btn btn-sm" id="rq-remove-btn" ${detail?.active ? "disabled" : ""}>Remove captured requests for this case</button><span class="muted">Deletes the trace files of every run in this case. Answers, judgments, and your verdict stay.</span></div>`
    : "";

  if (!s.calls.length) {
    els.requestsBody.innerHTML = `<p class="rq-state">${escapeHtml(stateText ?? "No captured requests for this run.")}</p>${removeBtn}`;
    bindRequestEvents();
    return;
  }

  const list = s.calls
    .map((c) => {
      const added = c.messages - c.unchanged_prefix;
      return `<button type="button" class="rq-call ${c.index === ru.callIndex ? "active" : ""}" data-rq-call="${c.index}">
        <span class="mono">#${c.index + 1}</span>
        <span>${c.error ? `<span class="pane-error">${escapeHtml(c.error)}</span>` : `${c.messages} msg${c.index > 0 ? ` (+${added})` : ""} · ${c.tools} tools`}</span>
        <span class="mono muted">${fmtBytes(c.request_bytes)}</span>
        ${c.response_captured === false ? `<span class="warn" title="ZDX wrote no response stream for this request: the send may have failed or was rejected.">no response</span>` : ""}
      </button>`;
    })
    .join("");

  const c = ru.call;
  const prevSummary = ru.callIndex > 0 ? s.calls[ru.callIndex - 1] : null;
  const sameCount = ru.callIndex !== null ? s.calls[ru.callIndex].unchanged_prefix : 0;
  let callHtml = `<div class="muted">Loading call...</div>`;
  if (c && c.error) callHtml = `<div class="pane-error">${escapeHtml(c.error)}</div>`;
  else if (c) {
    const earlier = c.messages.slice(0, sameCount);
    const fresh = c.messages.slice(sameCount);
    callHtml = `
      <div class="rq-meta mono">model ${escapeHtml(c.model ?? "?")} · ${escapeHtml(c.route)} body · ${fmtBytes(c.request_bytes)}</div>
      <details class="rq-section" open>
        <summary>System instructions ${c.system ? `<span class="muted">(${escapeHtml(c.system.source)}, ${c.system.text.length.toLocaleString("en-US")} chars)</span>` : ""}</summary>
        ${c.system ? `<pre class="rq-pre rq-system">${escapeHtml(c.system.text)}</pre>` : `<div class="muted">This body has no system instructions field.</div>`}
      </details>
      <details class="rq-section" open>
        <summary>Messages <span class="muted">(${c.messages.length}${prevSummary ? `, ${fresh.length} new since #${ru.callIndex}` : ""})</span></summary>
        ${earlier.length ? `<details class="rq-earlier"><summary>${earlier.length} message${earlier.length > 1 ? "s" : ""} same as in #${ru.callIndex}</summary>${earlier.map((m, i) => renderRequestMessage(m, i + 1)).join("")}</details>` : ""}
        ${fresh.map((m, i) => renderRequestMessage(m, sameCount + i + 1)).join("")}
      </details>
      <details class="rq-section">
        <summary>Tools <span class="muted">(${c.tools.length}${c.tools.length ? `: ${escapeHtml(c.tools.map((t) => t.name).join(", "))}` : ""})</span></summary>
        ${c.tools.map((t) => `<details class="rq-tool"><summary class="mono">${escapeHtml(t.name)}</summary>${t.description ? `<pre class="rq-pre">${escapeHtml(t.description)}</pre>` : ""}<pre class="rq-pre">${escapeHtml(JSON.stringify(t.schema, null, 2))}</pre></details>`).join("")}
      </details>
      <details class="rq-section">
        <summary>Other fields <span class="muted">(${Object.keys(c.settings).length}: ${escapeHtml(Object.keys(c.settings).join(", "))})</span></summary>
        <pre class="rq-pre">${escapeHtml(JSON.stringify(c.settings, null, 2))}</pre>
      </details>
      <details class="rq-section" id="rq-raw">
        <summary>Raw body <span class="muted">(exact file)</span></summary>
        ${ru.showRaw ? `<pre class="rq-pre">${escapeHtml(c.raw)}</pre>` : ""}
      </details>`;
  }

  els.requestsBody.innerHTML = `
    <p class="rq-state">${s.calls.length} request${s.calls.length > 1 ? "s" : ""} captured locally by <span class="mono">zdx --debug-trace</span>: the JSON bodies the zdx client built before sending. Not included: HTTP headers (ZDX does not save them) and what the provider did after receiving them.${s.state === "interrupted" ? " The run was interrupted, so the last request may be partial." : ""}</p>
    <div class="rq-calls">${list}</div>
    ${callHtml}
    ${removeBtn}
  `;
  bindRequestEvents();
}

function bindRequestEvents() {
  const ru = state.reqUi;
  els.requestsBody.querySelectorAll("[data-rq-call]").forEach((b) => {
    b.addEventListener("click", () => selectRequestCall(Number(b.getAttribute("data-rq-call"))));
  });
  const raw = document.getElementById("rq-raw");
  raw?.addEventListener("toggle", () => {
    if (raw.open && !ru.showRaw) {
      ru.showRaw = true;
      renderRequests();
      document.getElementById("rq-raw")?.setAttribute("open", "");
    }
  });
  document.getElementById("rq-remove-btn")?.addEventListener("click", async (e) => {
    if (!confirm("Delete the captured request files for every run in this case? Answers, judgments, and your verdict are kept.")) return;
    e.currentTarget.disabled = true;
    try {
      await fetchJson(`/api/cases/${encodeURIComponent(ru.caseId)}/requests/remove`, { method: "POST", body: "{}" });
      await refreshCaseDetail();
      await openRequests(ru.runId);
    } catch (err) {
      ru.error = err instanceof Error ? err.message : String(err);
      renderRequests();
    }
  });
}

function renderAll() {
  renderTopbar();
  if (state.view === "new") {
    composer.render();
    return;
  }
  renderWorkspace();
  if (state.activeDrawer === "details") renderDetailsDrawer();
  if (state.activeDrawer === "verdict") renderVerdictDrawer();
}

function formatTokens(n) {
  if (typeof n !== "number" || !Number.isFinite(n)) return "-";
  return n >= 10000 ? `${(n / 1000).toFixed(0)}k` : n.toLocaleString("en-US");
}

function formatBytes(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(0)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

function renderReadsMatrix(runs) {
  const allPaths = new Set();
  for (const r of runs) for (const f of r.files_read ?? []) allPaths.add(f.path);
  if (!allPaths.size) return "";
  const paths = [...allPaths].sort();
  const readBy = (r, p) => (r.files_read ?? []).some((f) => f.path === p);
  return `
    <section class="runs-card" aria-label="Files read per run">
      <div class="runs-scroll" tabindex="0" aria-label="Files read table, scrolls sideways">
      <table class="runs-table reads-matrix">
        <thead>
          <tr><th>File read</th>${runs.map((r) => `<th>${escapeHtml(r.label)}</th>`).join("")}</tr>
        </thead>
        <tbody>
          ${paths
            .map((p) => {
              const count = runs.filter((r) => readBy(r, p)).length;
              return `<tr class="${count === 1 ? "only-one" : ""}"><td class="mono">${escapeHtml(p)}</td>${runs
                .map((r) => `<td class="mono">${readBy(r, p) ? "&#10003;" : ""}</td>`)
                .join("")}</tr>`;
            })
            .join("")}
        </tbody>
      </table>
      </div>
      <button type="button" class="runs-more hidden" data-runs-more></button>
    </section>
  `;
}

async function ensureModels() {
  if (state.models || state.modelsError) return;
  try {
    const resp = await fetchJson("/api/models");
    state.models = resp.models ?? [];
  } catch (err) {
    state.modelsError = err instanceof Error ? err.message : String(err);
    state.models = [];
  }
}

const composer = createComposer({
  workspace: els.workspace,
  fetchJson,
  escapeHtml,
  models: () => state.models,
  loadModels: () => ensureModels(),
  setTitle: (text) => {
    els.topbarTitle.textContent = text;
  },
  onLaunched: async (id) => {
    const [status, casesResp] = await Promise.all([fetchJson("/api/status"), fetchJson("/api/cases")]);
    state.status = status;
    state.cases = casesResp.cases ?? [];
    els.topbarCaseCount.textContent = String(state.cases.length);
    renderRolePills();
    await selectCase(id);
  },
});

function enterComposer() {
  clearTimeout(state.pollTimer);
  state.view = "new";
  setDrawer(null);
  const nextUrl = new URL(window.location.href);
  nextUrl.searchParams.delete("case");
  nextUrl.searchParams.set("new", "1");
  window.history.replaceState(null, "", nextUrl);
  renderTopbar();
  renderCaseList();
  ensureModels().then(() => {
    if (state.view === "new") composer.render();
  });
}

function openNewExperiment() {
  enterComposer();
  composer.openStart();
  window.scrollTo(0, 0);
}

function editAgain(detail) {
  enterComposer();
  composer.openFromCase(detail);
  window.scrollTo(0, 0);
}

const THINKING_OPTIONS = ["", "off", "low", "medium", "high", "xhigh", "max"];

function applySynchronizedViewportScale() {
  const stages = Array.from(document.querySelectorAll("[data-stage-pane]"));
  if (!stages.length) return;

  const vpW = state.viewport.width;
  const vpH = state.viewport.height;

  let scale = 1;
  if (state.scaleMode === "fit") {
    const widths = stages.map((el) => Math.max(160, el.clientWidth - 24));
    scale = Math.min(1, Math.min(...widths) / vpW);
  }

  const scaledW = Math.round(vpW * scale);
  const scaledH = Math.round(vpH * scale);
  const pct = Math.round(scale * 100);

  for (const stage of stages) {
    const outer = stage.querySelector("[data-viewport-outer]");
    const inner = stage.querySelector("[data-viewport-inner]");
    const readout = stage.parentElement?.querySelector("[data-scale-readout]");
    if (outer && inner) {
      outer.style.width = `${scaledW}px`;
      outer.style.height = `${scaledH}px`;
      inner.style.width = `${vpW}px`;
      inner.style.height = `${vpH}px`;
      inner.style.transform = `scale(${scale})`;
    }
    if (readout) {
      readout.textContent = `${vpW} x ${vpH} @ ${pct}%`;
    }
  }
}

async function showPreview(frame) {
  const res = await localRequest(frame.dataset.preview);
  if (!res.ok) throw new Error("Preview unavailable");
  const policy = res.headers.get("content-security-policy")?.split("; frame-ancestors")[0];
  if (!policy?.startsWith("default-src 'none'")) throw new Error("Missing preview policy");
  // Parse inertly. CSP blocks subresources, not same-frame link navigation.
  const template = document.createElement("template");
  template.innerHTML = await res.text();
  template.content.querySelectorAll("meta[http-equiv],base,link,script,iframe,object,embed,svg animate,svg set").forEach(el => el.remove());
  template.content.querySelectorAll("a,area").forEach(el => {
    el.removeAttribute("href");
    el.removeAttribute("xlink:href");
    el.removeAttribute("ping");
  });
  frame.srcdoc = `<!doctype html><meta http-equiv="Content-Security-Policy" content="${escapeHtml(policy)}">${template.innerHTML}`;
}

async function hydrateLazyText(caseId) {
  for (const frame of document.querySelectorAll("iframe[data-preview]")) {
    showPreview(frame).catch(() => frame.replaceWith("Could not load this private preview."));
  }
  const nodes = document.querySelectorAll("[data-lazy-text]");
  for (const node of nodes) {
    const kind = node.getAttribute("data-lazy-text");
    const runId = node.getAttribute("data-run-id");
    if (!kind || !runId) continue;
    const key = `${caseId}:${runId}:${kind}`;
    const show = (text) => {
      if (kind === "output") {
        const html = formatAnswer(text, runId);
        if (node.classList.contains("md-view")) node.innerHTML = `<div class="md-body">${html}</div>`;
        else node.innerHTML = html;
      }
      else node.textContent = text;
    };
    if (state.textCache.has(key)) {
      show(state.textCache.get(key));
      continue;
    }
    try {
      const res = await localRequest(
        `/api/cases/${encodeURIComponent(caseId)}/runs/${encodeURIComponent(runId)}/${kind}`,
      );
      const text = res.ok ? await res.text() : `Could not load ${kind} (${res.status})`;
      state.textCache.set(key, text);
      if (res.ok) show(text);
      else node.textContent = text;
    } catch (err) {
      node.textContent = `Error: ${err instanceof Error ? err.message : String(err)}`;
    }
  }
}

// Global event wiring
els.casesDrawerBtn.addEventListener("click", () => {
  setDrawer(state.activeDrawer === "cases" ? null : "cases");
});
els.newExperimentBtn.addEventListener("click", () => openNewExperiment());
els.detailsDrawerBtn.addEventListener("click", () => {
  setDrawer(state.activeDrawer === "details" ? null : "details");
});
els.verdictDrawerBtn.addEventListener("click", () => {
  setDrawer(state.activeDrawer === "verdict" ? null : "verdict");
});
els.closeCasesBtn.addEventListener("click", () => setDrawer(null));
els.closeDetailsBtn.addEventListener("click", () => setDrawer(null));
els.closeVerdictBtn.addEventListener("click", () => setDrawer(null));
els.closeRequestsBtn.addEventListener("click", () => setDrawer(null));
els.scrim.addEventListener("click", () => setDrawer(null));
els.reloadBtn.addEventListener("click", () => loadAll(true));

els.searchInput.addEventListener("input", () => {
  state.searchQuery = els.searchInput.value;
  renderCaseList();
});

// From the search field: Enter opens the first match, Down moves into the
// list, Esc clears the filter. Up and Down move between cases.
els.searchInput.addEventListener("keydown", (e) => {
  if (e.key === "Enter") {
    const first = getFilteredCases()[0];
    if (!first) return;
    e.preventDefault();
    setDrawer(null);
    selectCase(first.id);
  } else if (e.key === "ArrowDown") {
    e.preventDefault();
    els.caseList.querySelector("[data-case-id]")?.focus();
  } else if (e.key === "Escape" && !state.activeDrawer && els.searchInput.value) {
    els.searchInput.value = "";
    state.searchQuery = "";
    renderCaseList();
  }
});

els.caseList.addEventListener("keydown", (e) => {
  if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
  const items = [...els.caseList.querySelectorAll("[data-case-id]")];
  const idx = items.indexOf(document.activeElement);
  if (idx === -1) return;
  e.preventDefault();
  if (e.key === "ArrowUp" && idx === 0) els.searchInput.focus();
  else items[Math.min(items.length - 1, Math.max(0, idx + (e.key === "ArrowDown" ? 1 : -1)))].focus();
});

els.themeBtn.addEventListener("click", async () => {
  const next = document.documentElement.dataset.theme === "light" ? "dark" : "light";
  applyTheme(next);
  try {
    await fetchJson("/api/preferences", { method: "PUT", body: JSON.stringify({ theme: next }) });
  } catch {
    els.themeBtn.title = "Could not save the theme for the next start";
  }
});

els.rolePills.addEventListener("click", (e) => {
  const btn = e.target.closest("button[data-role]");
  if (!btn) return;
  state.roleFilter = btn.getAttribute("data-role") ?? "all";
  renderRolePills();
  renderCaseList();
});

els.verdictPills.addEventListener("click", (e) => {
  const btn = e.target.closest("button[data-verdict]");
  if (!btn) return;
  state.verdictFilter = btn.getAttribute("data-verdict") ?? "all";
  els.verdictPills.querySelectorAll("button").forEach((b) => b.classList.toggle("active", b === btn));
  renderCaseList();
});

els.caseList.addEventListener("click", (e) => {
  const item = e.target.closest("button[data-case-id]");
  if (!item) return;
  const id = item.getAttribute("data-case-id");
  if (id) {
    setDrawer(null);
    selectCase(id);
  }
});

window.addEventListener("resize", () => {
  requestAnimationFrame(applySynchronizedViewportScale);
  requestAnimationFrame(() => els.workspace.querySelectorAll(".runs-card").forEach(syncRunsScroll));
});

// A runs table wider than its card scrolls inside the card. The first two
// columns stay put, and a button names how many columns are out of view.
function syncRunsScroll(card) {
  const scroller = card.querySelector(".runs-scroll");
  const more = card.querySelector("[data-runs-more]");
  if (!scroller) return;
  const overflows = scroller.scrollWidth > scroller.clientWidth + 1;
  const atEnd = scroller.scrollLeft + scroller.clientWidth >= scroller.scrollWidth - 1;
  card.classList.toggle("overflows", overflows);
  card.classList.toggle("scrolled", overflows && scroller.scrollLeft > 0);
  card.classList.toggle("at-end", !overflows || atEnd);
  const first = scroller.querySelector("tr th, tr td");
  if (first) card.style.setProperty("--first-col", `${first.getBoundingClientRect().width}px`);
  if (!more) return;
  more.classList.toggle("hidden", !overflows);
  if (!overflows) return;
  const edge = scroller.getBoundingClientRect().right;
  const hidden = [...scroller.querySelectorAll("thead tr:first-child th")].filter((th) => th.getBoundingClientRect().right > edge + 1).length;
  more.textContent = atEnd ? "\u2190 Back to the first columns" : `${hidden} more column${hidden === 1 ? "" : "s"} \u2192`;
  more.setAttribute("aria-label", atEnd ? "Scroll the table back to the first columns" : `Scroll the table to show ${hidden} more column${hidden === 1 ? "" : "s"}`);
}

function bindRunsScroll() {
  for (const card of els.workspace.querySelectorAll(".runs-card")) {
    const scroller = card.querySelector(".runs-scroll");
    scroller?.addEventListener("scroll", () => syncRunsScroll(card), { passive: true });
    card.querySelector("[data-runs-more]")?.addEventListener("click", () => {
      const atEnd = card.classList.contains("at-end");
      const pinned = [...scroller.querySelectorAll("thead tr:first-child th")].slice(0, 2).reduce((w, th) => w + th.getBoundingClientRect().width, 0);
      scroller.scrollBy({ left: atEnd ? -scroller.scrollWidth : Math.max(120, scroller.clientWidth - pinned - 24), behavior: "smooth" });
    });
    requestAnimationFrame(() => syncRunsScroll(card));
  }
}

window.addEventListener("keydown", (e) => {
  if (els.app.classList.contains("hidden")) return;
  if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "k") {
    e.preventDefault();
    openCaseSearch();
    return;
  }
  if (e.key === "Escape" && state.activeDrawer) {
    setDrawer(null);
    return;
  }
  const tag = document.activeElement?.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;

  if (e.key === "r" && !e.metaKey && !e.ctrlKey) {
    loadAll(true);
  } else if (e.key === "j" || e.key === "k") {
    const filtered = getFilteredCases();
    if (!filtered.length) return;
    const idx = filtered.findIndex((c) => c.id === state.selectedCaseId);
    const nextIdx =
      e.key === "j" ? Math.min(filtered.length - 1, idx + 1) : Math.max(0, idx - 1);
    if (filtered[nextIdx] && filtered[nextIdx].id !== state.selectedCaseId) {
      selectCase(filtered[nextIdx].id);
    }
  }
});

async function start() {
  const code = location.hash.slice(1);
  history.replaceState(null, "", "/");
  if (code) {
    apiToken = code;
    const session = await fetchJson("/api/session", { method: "POST", body: "{}" });
    apiToken = session.token;
    sessionStorage.setItem("eval-session", apiToken);
  }
  if (!apiToken) return;
  await loadTheme();
  await loadAll(false);
  document.getElementById("locked").remove();
  document.getElementById("app").classList.remove("hidden");
}

if (!/Mac|iPhone|iPad/.test(navigator.platform)) els.searchHint.textContent = "Ctrl K";
applyTheme(document.documentElement.dataset.theme, false);
setDrawer(null);

start().catch(() => {
  sessionStorage.removeItem("eval-session");
  document.querySelector("#locked p").textContent = "Could not open the private store. Check its permissions and restart zdx eval for a fresh link.";
}).finally(() => {
  delete document.documentElement.dataset.themePending;
});
