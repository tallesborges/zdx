// The experiment composer: three starting points (Custom, a ZDX feature, a
// replay) that all end in the same editable task, review, and launch.
// Nothing reaches a provider before the review's explicit confirmation.

const THINKING = ["", "off", "low", "medium", "high", "xhigh", "max"];
const RUNNABLE = ["read", "grep", "glob", "bash", "edit", "write", "apply_patch", "web_search", "fetch_webpage", "todo_write", "git", "gh_api"];
// Tools that can change files: they run only in a private empty folder per trial.
const WRITERS = ["bash", "edit", "write", "apply_patch"];
const MAX_FILE_CHARS = 1_000_000;

export const PRESETS = {
  custom: { name: "Custom prompt", kind: "custom", blurb: "Your system prompt and message. Tools stay off unless you add them." },
  tldr: { name: "TLDR", kind: "helper", blurb: "Recaps a saved thread for when you come back to it." },
  handoff: { name: "Handoff", kind: "helper", blurb: "Writes background for a new chat. Eval creates no topic." },
  read_thread: { name: "Read Thread", kind: "helper", blurb: "Answers one goal from a saved thread." },
  explorer: { name: "Explorer", kind: "role", blurb: "Read-only exploration with its native tools." },
  oracle: { name: "Oracle", kind: "role", blurb: "Reasoning advisor with read-only tools." },
  "html-artifact-specialist": { name: "HTML specialist", kind: "role", blurb: "Builds one page. Compare the rendered pages." },
  orchestrator: { name: "Orchestrator decision", kind: "decision", blurb: "What it would do with one message. Tools are offered, never run." },
};

const FIDELITY = {
  new: ["New", "Written here."],
  exact: ["Exact", "The saved input, byte for byte."],
  reconstructed: ["Rebuilt", "Built again by this ZDX. Parts are current, not historical."],
  edited: ["Edited", "Changed after import, so it is no longer the replayed input."],
};

export function createComposer(ctx) {
  const { fetchJson, escapeHtml: esc } = ctx;
  let cs = null;

  const models = () => ctx.models() ?? [];
  const modelInfo = (id) => models().find((m) => m.id === id);
  const kindOf = () => PRESETS[cs.task.preset].kind;

  function fresh() {
    return {
      step: "start",
      task: null,
      configs: [],
      repeats: 1,
      blind: false,
      capture: false,
      includeOriginal: true,
      root: "",
      title: "",
      setupId: null,
      saved: null,
      busy: null,
      error: null,
      baseline: null,
      setups: null,
      importer: { id: "", loading: false, preview: null, use: null, goal: "", message: null, error: null, confirm: false, saving: false },
      review: null,
      skill: null,
      useSkill: false,
    };
  }

  async function baseline() {
    // Setups start from the model list too, so both are loaded first.
    const [b] = await Promise.all([cs.baseline ?? fetchJson("/api/baseline"), ctx.loadModels()]);
    cs.baseline = b;
    return cs.baseline;
  }

  function newTask(preset) {
    return {
      preset,
      kind: PRESETS[preset].kind,
      system: "",
      user: "",
      context: [],
      tools: { mode: "none", names: [] },
      criteria: "",
      runtime_context: null,
      source: { kind: preset === "custom" ? "manual" : "preset", fidelity: "new", notes: [] },
    };
  }

  function baselineConfig(task) {
    const b = task.baseline;
    const known = b?.model && modelInfo(b.model);
    if (b?.model && !known && models().length) {
      task.source.notes = [...(task.source.notes ?? []), `Your current setting uses ${b.model}, which is not in the model list here (its provider may be off). Pick a model.`];
    }
    return [{ name: known ? "Current ZDX setting" : "Setup 1", model: known ? b.model : "", thinking: known ? (b.thinking ?? "") : "" }];
  }

  // ---- entry points ----

  async function openStart() {
    cs = fresh();
    render();
    try {
      const [b, s] = await Promise.all([baseline(), fetchJson("/api/setups")]);
      cs.setups = s.setups ?? [];
      cs.baseline = b;
    } catch (err) {
      cs.error = err.message;
    }
    if (cs?.step === "start") render();
  }

  async function openPreset(preset) {
    cs.error = null;
    cs.busy = `Loading ${PRESETS[preset].name}…`;
    render();
    try {
      const b = await baseline();
      const task = newTask(preset);
      const kind = PRESETS[preset].kind;
      if (kind === "helper") {
        const h = b.helpers.find((x) => x.kind === preset);
        task.helper = { kind: preset, template: h.template, transcript: "", goal: "", capabilities: "" };
        task.baseline = { model: h.model, thinking: h.thinking, thinking_source: h.thinking_source, config_key: h.config_key, default_rule: h.default_rule, caller_thinking: h.caller_thinking };
        task.source.notes = [`Baseline is your ${h.config_key}: ${h.spec}. Effort: ${h.thinking} (${h.thinking_source}).`, "Helpers send no system prompt and no tools."];
      } else if (kind === "role") {
        const r = b.roles.find((x) => x.name === preset);
        if (r?.model) task.baseline = { model: r.model, thinking: r.thinking, thinking_source: r.override_model ? "your override" : "role definition" };
        task.source.notes = r?.error ? [r.error] : [`Baseline: ${r?.model}@${r?.thinking} (${r?.override_model ? "your override" : "role definition"}, ${r?.source}).`, "Native tools run for real. A root folder is where the run starts, not a sandbox."];
      } else if (kind === "decision") {
        const role = await fetchJson("/api/prepare/role", { method: "POST", body: JSON.stringify({ name: "orchestrator", surface: "telegram" }) });
        task.system = role.system_prompt;
        task.runtime_context = role.runtime_context;
        task.tools = { mode: "offer", names: (role.tools ?? []).map((t) => t.toLowerCase()) };
        task.baseline = { model: role.model, thinking: role.thinking, thinking_source: `orchestrator profile (${role.surface})` };
        task.source.notes = [...role.notes, `Rendered for the ${role.surface} surface by this ZDX.`];
      }
      if (cs.step !== "start") return;
      cs.task = task;
      cs.configs = baselineConfig(task);
      cs.title = "";
      cs.step = "edit";
      cs.busy = null;
    } catch (err) {
      cs.busy = null;
      cs.error = err.message;
    }
    render();
  }

  async function openSetup(id) {
    cs.busy = "Opening setup…";
    render();
    try {
      const { setup } = await fetchJson(`/api/setups/${encodeURIComponent(id)}`);
      await baseline();
      loadSetup(setup);
      if (setup.html) await loadInstructions(setup.html);
    } catch (err) {
      cs.busy = null;
      cs.error = err.message;
    }
    render();
  }

  // A setup saved in HTML instruction mode reopens in that mode, against the
  // baseline it was written for. When that baseline is no longer the one
  // Eval would use, the setup says so before anything is reviewed.
  async function loadInstructions(html) {
    let skill = null;
    if (html.skill_case) {
      const detail = await fetchJson(`/api/cases/${encodeURIComponent(html.skill_case)}`).then((r) => r.case).catch(() => null);
      if (detail?.html_skill?.hash === html.skill_hash) {
        skill = detail.html_skill;
        cs.skillCase = html.skill_case;
      }
    }
    skill ??= await fetchJson("/api/html-skill");
    cs.skill = skill;
    cs.useSkill = true;
    cs.root = "";
    if (skill.hash !== html.skill_hash) {
      cs.task.source.notes = [...(cs.task.source.notes ?? []),
        "The HTML instructions changed since this setup was saved. Each setup keeps its own instructions; the shared baseline is the installed one now."];
    }
    for (const c of cs.configs) c.instructions ??= skill.body;
  }

  function loadSetup(setup) {
    cs.task = structuredClone(setup.task);
    cs.task.system ??= "";
    cs.configs = (setup.configurations ?? []).map((c) => ({ ...c, thinking: c.thinking ?? "" }));
    if (!cs.configs.length) cs.configs = baselineConfig(cs.task);
    cs.title = setup.title ?? "";
    cs.setupId = setup.id;
    cs.root = setup.root ?? "";
    cs.repeats = setup.repeats ?? 1;
    cs.blind = setup.blind === true;
    cs.includeOriginal = setup.include_original !== false;
    cs.useSkill = false;
    cs.skill = null;
    cs.skillCase = undefined;
    cs.step = "edit";
    cs.busy = null;
  }

  async function openFromCase(detail) {
    cs = fresh();
    cs.busy = "Loading the saved input…";
    render();
    try {
      await baseline();
      let task;
      let variants = [];
      try {
        const input = await fetchJson(`/api/cases/${encodeURIComponent(detail.id)}/input`);
        task = input.task;
        variants = input.variants ?? [];
      } catch {
        task = null;
      }
      if (!task) {
        task = newTask(detail.role in PRESETS ? detail.role : "explorer");
        task.user = detail.prompt ?? "";
      }
      task.system ??= "";
      task.source = { ...task.source, kind: "case", case_id: detail.id };
      cs.task = task;
      cs.configs = (detail.configurations ?? []).map((c, i) => ({
        name: c.name ?? `Setup ${i + 1}`, model: c.model, thinking: c.thinking ?? "", instructions: c.instructions,
        ...(variants[i]?.system !== undefined && variants[i]?.system !== null ? { system: variants[i].system } : {}),
        ...(variants[i]?.template !== undefined && variants[i]?.template !== null ? { template: variants[i].template } : {}),
      }));
      if (!cs.configs.length) cs.configs = baselineConfig(task);
      cs.title = detail.title ?? "";
      cs.root = detail.workspace?.source_root ?? "";
      cs.repeats = detail.repeats ?? 1;
      cs.blind = detail.runs?.some((r) => r.alias) ?? false;
      if (detail.html_skill) {
        cs.skill = detail.html_skill;
        cs.skillCase = detail.id;
        cs.useSkill = true;
      }
      cs.step = "edit";
      cs.busy = null;
    } catch (err) {
      cs.busy = null;
      cs.error = err.message;
    }
    render();
  }

  // ---- import (replay a previous ZDX run) ----

  async function inspectThread() {
    const im = cs.importer;
    im.error = null;
    im.preview = null;
    im.use = null;
    im.confirm = false;
    if (!im.id.trim()) return;
    im.loading = true;
    render();
    try {
      im.preview = await fetchJson("/api/import/inspect", { method: "POST", body: JSON.stringify({ thread_id: im.id.trim() }) });
      im.use = importChoices()[0]?.use ?? null;
      im.message = im.preview.user_messages.length - 1;
    } catch (err) {
      im.error = err.message;
    }
    im.loading = false;
    render();
  }

  async function confirmImport() {
    const im = cs.importer;
    im.saving = true;
    im.error = null;
    render();
    try {
      const { setup } = await fetchJson("/api/import", {
        method: "POST",
        body: JSON.stringify({ thread_id: im.preview.id, use: im.use, goal: importGoal(), message_index: im.message, confirm: true }),
      });
      await baseline();
      const keep = cs.step === "edit" ? { criteria: cs.task.criteria, configs: cs.configs, title: cs.title } : null;
      loadSetup(setup);
      if (keep) {
        cs.task.criteria = keep.criteria;
        if (keep.configs.some((c) => c.model)) cs.configs = keep.configs;
        cs.title = keep.title || cs.title;
      }
      cs.importer = fresh().importer;
    } catch (err) {
      im.error = err.message;
    }
    im.saving = false;
    render();
  }

  // ---- request bodies ----

  function taskForServer() {
    const t = structuredClone(cs.task);
    if (t.kind === "custom" || t.kind === "decision") t.system = t.system ?? "";
    return t;
  }

  function experimentInput() {
    const kind = kindOf();
    const wantsRoot = kind === "role" || (kind === "custom" && cs.task.tools.mode === "run");
    return {
      title: cs.title,
      task: taskForServer(),
      root: wantsRoot && cs.root.trim() && !cs.useSkill ? cs.root.trim() : null,
      runs: cs.configs.map((c) => {
        const out = { name: c.name.trim(), model: c.model, thinking: c.thinking };
        if (c.system !== undefined) out.system = c.system;
        if (c.template !== undefined) out.template = c.template;
        if (cs.useSkill) out.instructions = c.instructions ?? cs.skill.body;
        return out;
      }),
      repeats: cs.repeats,
      blind: cs.blind && totalSetups() > 1,
      capture_requests: cs.capture === true,
      include_original: cs.includeOriginal && Boolean(cs.task.source.original_answer),
      setup_id: cs.setupId ?? undefined,
      skill_hash: cs.useSkill ? cs.skill.hash : undefined,
      skill_case: cs.useSkill ? cs.skillCase : undefined,
    };
  }

  function totalSetups() {
    return cs.configs.length + (cs.includeOriginal && cs.task.source.original_answer ? 1 : 0);
  }

  function problems() {
    const out = [];
    const t = cs.task;
    const kind = kindOf();
    if (kind === "custom" && !t.user.trim()) out.push("Write the user message.");
    if (kind === "role" && !t.user.trim()) out.push("Write the task.");
    if (kind === "decision" && !t.user.trim()) out.push("Write the message to decide on.");
    if (kind === "helper") {
      // A saved input that could not be split is sent as saved: its goal or
      // next message is inside it and cannot be written apart.
      const exact = t.helper.exact_input !== undefined;
      if (!t.helper.transcript.trim() && !exact) out.push("Load a thread or paste a transcript.");
      if (t.preset === "read_thread" && !exact && !t.helper.goal.trim()) out.push("Write the goal.");
      if (t.preset === "handoff" && !exact && !t.helper.goal.trim()) out.push("Write the next message.");
    }
    if (kind === "custom" && t.tools.mode !== "none" && !t.tools.names.length) out.push("Pick at least one tool, or turn tools off.");
    const writers = kind === "custom" && t.tools.mode === "run" && cs.root.trim() ? t.tools.names.filter((n) => WRITERS.includes(n)) : [];
    if (writers.length) out.push(`${writers.join(", ")} can change files, so ${writers.length > 1 ? "they run" : "it runs"} only in a new empty folder per trial. Clear the start folder.`);
    if (cs.configs.some((c) => !modelInfo(c.model))) out.push("Pick a model for each setup.");
    const names = cs.configs.map((c) => c.name.trim().toLowerCase());
    if (names.includes("") || new Set(names).size !== names.length) out.push("Give each setup a different name.");
    return out;
  }

  function markEdited() {
    if (cs.task.source.fidelity === "exact" || cs.task.source.fidelity === "reconstructed") {
      cs.task.source.fidelity = "edited";
      const chip = ctx.workspace.querySelector("[data-fidelity]");
      if (chip) chip.outerHTML = fidelityChip(cs.task.source);
    }
    cs.saved = null;
  }

  async function saveSetup() {
    cs.busy = "Saving…";
    render();
    try {
      const input = experimentInput();
      const { setup } = await fetchJson("/api/setups", {
        method: "POST",
        body: JSON.stringify({ id: cs.setupId ?? undefined, title: cs.title || defaultTitle(), task: input.task, configurations: input.runs,
          root: input.root, repeats: cs.repeats, blind: cs.blind, include_original: cs.includeOriginal,
          html: cs.useSkill ? { skill_hash: cs.skill.hash, ...(cs.skillCase ? { skill_case: cs.skillCase } : {}) } : null }),
      });
      cs.setupId = setup.id;
      cs.task.source = setup.task.source;
      cs.saved = `Saved ${new Date(setup.updated_at).toLocaleTimeString()}`;
    } catch (err) {
      cs.error = err.message;
    }
    cs.busy = null;
    render();
  }

  function defaultTitle() {
    const t = cs.task;
    if (t.kind === "helper") return `${PRESETS[t.preset].name}${t.source.title ? ` · ${t.source.title}` : ""}`;
    return (t.user.split("\n")[0] || PRESETS[t.preset].name).slice(0, 80);
  }

  async function review() {
    cs.error = null;
    cs.review = { loading: true, data: null, error: null, confirmed: false, launching: false };
    cs.step = "review";
    render();
    window.scrollTo(0, 0);
    try {
      cs.review.data = await fetchJson("/api/experiments/preview", { method: "POST", body: JSON.stringify(experimentInput()) });
    } catch (err) {
      cs.review.error = err.message;
    }
    cs.review.loading = false;
    render();
  }

  async function launch() {
    const rv = cs.review;
    if (!rv?.data || !rv.confirmed || rv.launching) return;
    rv.launching = true;
    rv.error = null;
    render();
    try {
      const created = await fetchJson("/api/experiments", {
        method: "POST",
        body: JSON.stringify({ ...experimentInput(), payload_hash: rv.data.payload_hash, confirm: true }),
      });
      cs = null;
      await ctx.onLaunched(created.id);
    } catch (err) {
      rv.launching = false;
      rv.error = err.message;
      render();
    }
  }

  // ---- rendering ----

  function fidelityChip(source) {
    const [label, detail] = FIDELITY[source?.fidelity ?? "new"] ?? FIDELITY.new;
    return `<span class="cx-fid cx-fid-${esc(source?.fidelity ?? "new")}" data-fidelity title="${esc(detail)}">${esc(label)}</span>`;
  }

  function render() {
    if (!cs) return;
    ctx.setTitle(cs.step === "start" ? "New experiment" : cs.step === "review" ? "Review" : PRESETS[cs.task.preset].name);
    if (cs.step === "start") renderStart();
    else if (cs.step === "edit") renderEditor();
    else renderReview();
  }

  function renderStart() {
    const b = cs.baseline;
    const helperLine = (kind) => {
      const h = b?.helpers?.find((x) => x.kind === kind);
      return h ? `${h.model}@${h.thinking}` : "";
    };
    const roleLine = (name) => {
      const r = b?.roles?.find((x) => x.name === name);
      return r?.model ? `${r.model}@${r.thinking}` : r?.error ? "unavailable" : "";
    };
    const im = cs.importer;
    const zdx = ["tldr", "handoff", "read_thread", "orchestrator", "explorer", "oracle", "html-artifact-specialist"];
    ctx.workspace.innerHTML = `
      <section class="cx-start">
        <header class="cx-hero">
          <span class="mono cx-kicker">ZDX / EVAL</span>
          <h2>What do you want to test?</h2>
          <p>Pick a starting point. Every part stays editable, and nothing is sent until you review it.</p>
        </header>
        ${cs.error ? `<div class="pane-error">${esc(cs.error)}</div>` : ""}
        ${cs.busy ? `<div role="status" class="muted">${esc(cs.busy)}</div>` : ""}
        <div class="cx-lanes">
          <article class="cx-lane">
            <span class="cx-num">1</span>
            <h3>Custom</h3>
            <p>Test any system prompt or task. The system prompt is sent as the system prompt, never inside your message.</p>
            <button type="button" class="btn btn-primary" data-start="custom">Start a custom prompt</button>
          </article>
          <article class="cx-lane">
            <span class="cx-num">2</span>
            <h3>ZDX feature</h3>
            <p>Start from the real prompt builder and your current settings. Change any part.</p>
            <div class="cx-presets">
              ${zdx.map((p) => `<button type="button" class="cx-preset" data-start="${p}">
                <strong>${esc(PRESETS[p].name)}</strong>
                <span>${esc(PRESETS[p].blurb)}</span>
                <span class="mono cx-base">${esc(PRESETS[p].kind === "helper" ? helperLine(p) : p === "orchestrator" ? roleLine("orchestrator") : roleLine(p))}</span>
              </button>`).join("")}
            </div>
          </article>
          <article class="cx-lane">
            <span class="cx-num">3</span>
            <h3>Replay</h3>
            <p>Bring in one earlier ZDX run by its thread id. You see what Eval would copy before anything is saved.</p>
            <form class="inline-row" id="cx-inspect">
              <input class="text-input mono" id="cx-thread" placeholder="thread id" value="${esc(im.id)}" autocomplete="off" spellcheck="false" aria-label="Thread id">
              <button type="submit" class="btn" ${im.loading ? "disabled" : ""}>${im.loading ? "Reading…" : "Inspect"}</button>
            </form>
            ${renderImportPreview()}
            <div class="cx-setups">
              <h4>Saved setups</h4>
              ${cs.setups === null ? `<p class="muted">Loading…</p>` : cs.setups.length ? cs.setups.map((s) => `
                <div class="cx-setup">
                  <button type="button" class="cx-setup-open" data-open-setup="${esc(s.id)}">
                    <strong>${esc(s.title)}</strong>
                    <span>${esc(PRESETS[s.preset]?.name ?? s.preset)} · ${fidelityChip({ fidelity: s.fidelity })} · ${esc(new Date(s.updated_at).toLocaleDateString())}</span>
                  </button>
                  <button type="button" class="icon-btn" data-delete-setup="${esc(s.id)}" aria-label="Delete ${esc(s.title)}">&times;</button>
                </div>`).join("") : `<p class="muted">None yet. Save a setup from the editor, or replay a run.</p>`}
              <p class="muted cx-small">To rerun a saved case, open it and choose Edit &amp; rerun.</p>
            </div>
          </article>
        </div>
        <p class="local-note">Eval keeps everything in <span class="mono">~/.zdx-eval</span>, owner-only. Launching sends the reviewed input to the providers you pick. Localhost is not offline.</p>
      </section>`;
    ctx.workspace.querySelectorAll("[data-start]").forEach((b) => (b.onclick = () => openPreset(b.dataset.start)));
    ctx.workspace.querySelectorAll("[data-open-setup]").forEach((b) => (b.onclick = () => openSetup(b.dataset.openSetup)));
    ctx.workspace.querySelectorAll("[data-delete-setup]").forEach((b) => (b.onclick = async () => {
      if (!confirm("Delete this saved setup? Cases launched from it stay.")) return;
      await fetchJson(`/api/setups/${encodeURIComponent(b.dataset.deleteSetup)}`, { method: "DELETE", body: "{}" }).catch((err) => (cs.error = err.message));
      cs.setups = (await fetchJson("/api/setups")).setups ?? [];
      render();
    }));
    bindImport();
  }

  // Inside a helper editor, only that helper's option is offered and the
  // editor's own goal field is used.
  function importChoices() {
    const p = cs.importer.preview;
    const editing = cs.step === "edit" && cs.task?.kind === "helper";
    return editing ? p.options.filter((o) => o.use === cs.task.preset) : p.options;
  }

  function importGoal() {
    return cs.step === "edit" && cs.task?.kind === "helper" ? cs.task.helper.goal : cs.importer.goal;
  }

  function renderImportPreview() {
    const im = cs.importer;
    if (im.error) return `<div class="pane-error">${esc(im.error)}</div>`;
    const p = im.preview;
    if (!p) return "";
    const choices = importChoices();
    const option = choices.find((o) => o.use === im.use);
    const editing = cs.step === "edit";
    const needsGoal = (im.use === "read_thread" || im.use === "handoff") && !editing;
    return `<div class="cx-import">
      <div class="cx-import-head"><strong>${esc(p.title)}</strong>
        <span class="muted mono">${esc(p.origin_kind ?? (p.persistent_profile ? `profile ${p.persistent_profile}` : "thread"))}</span></div>
      <dl class="cx-facts">
        <div><dt>Messages</dt><dd>${p.user_messages.length} in · ${p.assistant_messages} out · ${p.tool_calls} tool calls</dd></div>
        <div><dt>Models</dt><dd class="mono">${esc(p.models_used.join(", ") || "not recorded")}</dd></div>
        <div><dt>Transcript</dt><dd>${p.transcript_chars.toLocaleString("en-US")} characters as formatted</dd></div>
      </dl>
      ${choices.length ? `<fieldset class="cx-uses"><legend>Replay as</legend>
        ${choices.map((o) => `<label class="check-row"><input type="radio" name="cx-use" value="${esc(o.use)}" ${o.use === im.use ? "checked" : ""}>
          <span><strong>${esc(o.label)}</strong> ${fidelityChip({ fidelity: o.fidelity })}<br><span class="muted">${esc(o.detail)}</span></span></label>`).join("")}
      </fieldset>` : `<p class="muted">${editing ? "This thread cannot be used for this helper. Start a Replay instead." : "Eval cannot replay this kind of thread."}</p>`}
      ${im.use === "decision" ? `<label class="field-label">Message
        <select class="select-input" id="cx-message">${p.user_messages.map((m) => `<option value="${m.index}" ${m.index === im.message ? "selected" : ""}>${m.index + 1}. ${esc(m.preview.slice(0, 90))}${m.answered ? "" : " (no saved answer)"}</option>`).join("")}</select></label>` : ""}
      ${needsGoal ? `<label class="field-label">${im.use === "handoff" ? "Next message" : "Goal"}
        <textarea class="textarea-input" id="cx-goal" rows="2">${esc(im.goal)}</textarea></label>` : ""}
      ${option?.use === "exact" && p.first_input ? `<details class="review-details"><summary>Saved input (start)</summary><pre class="prompt-pre">${esc(p.first_input)}</pre></details>` : ""}
      ${option?.use === "exact" && p.first_answer ? `<details class="review-details"><summary>Answer to that request (start)</summary><pre class="prompt-pre">${esc(p.first_answer)}</pre></details>` : ""}
      ${option?.use === "exact" && p.continued ? `<p class="muted cx-small">This thread continued after its first request. Only the first request and its answer are used.</p>` : ""}
      ${option ? `<p class="muted cx-small">The full input is shown in the review, before anything is sent.</p>` : ""}
      ${option ? `<label class="check-row"><input type="checkbox" id="cx-import-ok" ${im.confirm ? "checked" : ""}>
        <span>Copy this input into the private Eval store. It stays on this computer and nothing is sent.</span></label>
      <button type="button" class="btn btn-primary" id="cx-import-go" ${im.confirm && !im.saving && (!needsGoal || im.goal.trim()) ? "" : "disabled"}>${im.saving ? "Saving…" : "Import and edit"}</button>
      ${editing && (im.use === "read_thread" || im.use === "handoff") ? `<p class="muted cx-small">Uses the ${im.use === "handoff" ? "next message" : "goal"} written below.</p>` : ""}` : ""}
    </div>`;
  }

  function bindImport() {
    const im = cs.importer;
    const form = document.getElementById("cx-inspect");
    if (form) form.onsubmit = (e) => {
      e.preventDefault();
      im.id = document.getElementById("cx-thread").value;
      inspectThread();
    };
    ctx.workspace.querySelectorAll("input[name=cx-use]").forEach((r) => (r.onchange = () => { im.use = r.value; im.confirm = false; render(); }));
    const goal = document.getElementById("cx-goal");
    if (goal) goal.oninput = () => {
      im.goal = goal.value;
      const go = document.getElementById("cx-import-go");
      if (go) go.disabled = !(im.confirm && im.goal.trim());
    };
    const msg = document.getElementById("cx-message");
    if (msg) msg.onchange = () => (im.message = Number(msg.value));
    const ok = document.getElementById("cx-import-ok");
    if (ok) ok.onchange = () => { im.confirm = ok.checked; render(); };
    const go = document.getElementById("cx-import-go");
    if (go) go.onclick = confirmImport;
  }

  // A blank level is left to ZDX: say which level that is today.
  function defaultLabel(kind) {
    const b = cs.baseline;
    if (kind === "helper") {
      const h = b?.helpers?.find((x) => x.kind === cs.task.preset);
      return `Helper default${h ? ` (${h.default_rule === "inherit" ? h.caller_thinking : "low"})` : ""}`;
    }
    if (kind === "role") {
      const r = b?.roles?.find((x) => x.name === cs.task.preset);
      return `Role default${r?.thinking ? ` (${r.thinking})` : ""}`;
    }
    return `Your default${b?.default_thinking ? ` (${b.default_thinking})` : ""}`;
  }

  function thinkingOptions(model, kind) {
    const info = modelInfo(model);
    const fixed = info?.reasoning === false;
    return (fixed ? ["off"] : THINKING).map((t) => [t, t || defaultLabel(kind)]);
  }

  function sourceBlock() {
    const s = cs.task.source;
    const notes = s.notes ?? [];
    return `<section class="cx-source">
      <div class="cx-source-head">
        <span class="cx-preset-chip">${esc(PRESETS[cs.task.preset].name)}</span>
        ${fidelityChip(s)}
        ${s.thread_id ? `<span class="mono muted">from thread ${esc(s.thread_id)}</span>` : s.kind === "case" ? `<span class="muted">from a saved case</span>` : ""}
        <button type="button" class="btn btn-sm cx-back" id="cx-back">Start over</button>
      </div>
      ${notes.length ? `<ul class="cx-notes">${notes.map((n) => `<li>${esc(n)}</li>`).join("")}</ul>` : ""}
    </section>`;
  }

  function contextBlock() {
    const t = cs.task;
    return `<div class="cx-context">
      <div class="config-head"><h3>Context <span class="muted cx-small">appended to the user message in labelled blocks</span></h3>
        <div class="config-actions"><button type="button" class="btn btn-sm" id="cx-add-text">+ Text</button>
          <label class="btn btn-sm cx-file">+ Files<input type="file" id="cx-add-file" multiple hidden></label></div></div>
      ${t.context.length ? t.context.map((c, i) => `<details class="cx-item" ${c.open ? "open" : ""} data-item="${i}">
        <summary><span class="badge badge-kind">${c.kind}</span> <input class="text-input cx-item-label" data-label="${i}" value="${esc(c.label)}" aria-label="Context label">
          <span class="muted mono">${c.content.length.toLocaleString("en-US")} chars</span>
          <button type="button" class="icon-btn" data-remove-item="${i}" aria-label="Remove context ${i + 1}">&times;</button></summary>
        <textarea class="textarea-input mono" data-content="${i}" rows="8" spellcheck="false">${esc(c.content)}</textarea>
      </details>`).join("") : `<p class="muted cx-small">None. Add notes or text files the model should read. Files are read in your browser; only their name and text are kept.</p>`}
    </div>`;
  }

  function toolsBlock() {
    const t = cs.task;
    const all = (cs.baseline?.tools ?? []).map((x) => x.toLowerCase());
    const list = t.tools.mode === "run" ? RUNNABLE.filter((x) => all.includes(x)) : all;
    return `<div class="cx-tools">
      <div class="config-head"><h3>Tools</h3>
        <div class="segmented" role="radiogroup" aria-label="Tool mode" id="cx-tool-mode">
          ${[["none", "Off"], ["offer", "Offer only"], ["run", "Run"]].map(([m, l]) => `<button type="button" role="radio" aria-checked="${t.tools.mode === m}" data-tool-mode="${m}" class="${t.tools.mode === m ? "active" : ""}">${l}</button>`).join("")}
        </div></div>
      <p class="muted cx-small">${t.tools.mode === "none" ? "No tools are sent." : t.tools.mode === "offer" ? "The model sees exactly these tools. Its first tool calls are recorded and the run ends there: nothing runs." : "Exactly these tools are sent, and they run for real. bash, edit, write and apply_patch run only in a new empty folder per trial; a start folder allows the read-only tools. Not a sandbox: bash can reach anything you can."}</p>
      ${t.tools.mode !== "none" ? `<div class="cx-chips">${list.map((name) => `<label class="cx-chip"><input type="checkbox" data-tool="${esc(name)}" ${t.tools.names.includes(name) ? "checked" : ""}><span class="mono">${esc(name)}</span></label>`).join("")}</div>` : ""}
      ${t.tools.mode === "run" ? rootField() : ""}
    </div>`;
  }

  function rootField() {
    return `<label class="field-label">Start folder (optional)
      <div class="inline-row"><input type="text" class="text-input mono" id="cx-root" placeholder="blank = a new empty private folder per trial" value="${esc(cs.root)}" autocomplete="off">
      <button type="button" class="btn" id="cx-pick">Open…</button></div></label>`;
  }

  function helperBlock() {
    const t = cs.task;
    const h = t.helper;
    const exact = h.exact_input !== undefined;
    const hasSource = Boolean(h.transcript.trim()) || exact;
    const goalLabel = t.preset === "handoff" ? "Next message" : "Goal";
    return `
      <div class="cx-helper-source">
        <h3>Source thread</h3>
        ${hasSource ? `<div class="cx-transcript-card">
            <span>${exact ? "Saved helper input" : "Transcript"} · <span class="mono">${(exact ? h.exact_input : h.transcript).length.toLocaleString("en-US")}</span> chars</span>
            <details class="review-details"><summary>View</summary><pre class="prompt-pre cx-long">${esc((exact ? h.exact_input : h.transcript).slice(0, 60_000))}${(exact ? h.exact_input : h.transcript).length > 60_000 ? `\n\n[${((exact ? h.exact_input : h.transcript).length - 60_000).toLocaleString("en-US")} more characters. The review shows all of it.]` : ""}</pre></details>
            ${t.source.kind !== "thread" ? `<button type="button" class="btn btn-sm" id="cx-clear-transcript">Replace</button>` : ""}
          </div>` : `
          <p class="muted cx-small">Load one saved thread by id, or paste a transcript. Nothing else from your history is read.</p>
          <form class="inline-row" id="cx-inspect">
            <input class="text-input mono" id="cx-thread" placeholder="thread id" value="${esc(cs.importer.id)}" autocomplete="off" spellcheck="false" aria-label="Thread id">
            <button type="submit" class="btn">${cs.importer.loading ? "Reading…" : "Inspect"}</button>
          </form>
          ${renderImportPreview()}
          <details class="review-details"><summary>Or paste a transcript</summary>
            <textarea class="textarea-input mono" id="cx-paste" rows="8" placeholder="### You&#10;…&#10;&#10;### Assistant&#10;…"></textarea>
            <button type="button" class="btn btn-sm" id="cx-use-paste">Use this text</button></details>`}
      </div>
      ${t.preset !== "tldr" && !exact ? `<label class="field-label">${goalLabel}
        <textarea class="textarea-input" id="cx-goal-edit" rows="2">${esc(h.goal)}</textarea></label>` : ""}
      ${t.preset !== "tldr" && exact ? `<div class="field-label">${goalLabel}
        <p class="muted cx-small" id="cx-goal-saved">${h.goal ? `Part of the saved input: <span class="mono">${esc(h.goal.length > 300 ? `${h.goal.slice(0, 300)}…` : h.goal)}</span>. ` : ""}It is sent inside the saved input, exactly as saved, and cannot be changed here.</p></div>` : ""}
      <details class="skill-editor" ${cs.openTemplate ? "open" : ""} id="cx-template-box">
        <summary>Rules sent with every run <span class="skill-status">${h.template === cs.baseline?.helpers?.find((x) => x.kind === t.preset)?.template ? "production template" : "edited template"}</span></summary>
        ${exact ? `<p class="muted cx-small">The current template does not reproduce the saved input, so it is sent as saved.</p>` : ""}
        <textarea class="textarea-input mono" id="cx-template" spellcheck="false" ${exact ? "disabled" : ""}>${esc(h.template)}</textarea>
        <p class="muted cx-small">Placeholders like <span class="mono">{{THREAD_CONTENT}}</span> are filled by ZDX's own builder.</p>
      </details>
      ${t.preset === "handoff" && !exact ? `<details class="review-details"><summary>Capabilities list (${h.capabilities ? `${h.capabilities.split("\n").length} lines` : "empty"})</summary>
        <textarea class="textarea-input mono" id="cx-capabilities" rows="6">${esc(h.capabilities)}</textarea></details>` : ""}`;
  }

  function inputBlock() {
    const t = cs.task;
    const kind = kindOf();
    if (kind === "custom") {
      return `
        <label class="field-label">System prompt <span class="muted cx-small">sent as the system prompt; leave empty to send none</span>
          <textarea class="textarea-input mono cx-system" id="cx-system" spellcheck="false" placeholder="You are…">${esc(t.system ?? "")}</textarea></label>
        <label class="field-label">User message
          <textarea class="textarea-input prompt-input" id="cx-user" placeholder="The task or question">${esc(t.user)}</textarea></label>
        ${contextBlock()}
        ${toolsBlock()}`;
    }
    if (kind === "helper") return helperBlock();
    if (kind === "decision") {
      return `
        <label class="field-label">Message to decide on
          <textarea class="textarea-input prompt-input" id="cx-user" placeholder="What the user sends in the topic">${esc(t.user)}</textarea></label>
        <details class="skill-editor"><summary>System prompt <span class="skill-status">${(t.system ?? "").length.toLocaleString("en-US")} chars</span></summary>
          <textarea class="textarea-input mono" id="cx-system" spellcheck="false">${esc(t.system ?? "")}</textarea></details>
        <details class="skill-editor"><summary>Runtime context <span class="skill-status">${t.runtime_context ? `${t.runtime_context.length.toLocaleString("en-US")} chars, before the message` : "none"}</span></summary>
          <textarea class="textarea-input mono" id="cx-runtime" spellcheck="false">${esc(t.runtime_context ?? "")}</textarea></details>
        <div class="cx-tools"><h3>Tools offered <span class="muted cx-small">recorded, never run</span></h3>
          <div class="cx-chips">${t.tools.names.map((n) => `<label class="cx-chip"><input type="checkbox" data-tool="${esc(n)}" checked><span class="mono">${esc(n)}</span></label>`).join("")}</div></div>`;
    }
    const isHtml = t.preset === "html-artifact-specialist";
    return `
      <label class="field-label">Task
        <textarea class="textarea-input prompt-input" id="cx-user" placeholder="${isHtml ? "What page should it build? Name the sources." : "What should it find out?"}">${esc(t.user)}</textarea></label>
      ${cs.useSkill ? `<div class="variant-note">Each run starts in its own folder with a private copy of the instructions. Use absolute source paths.</div>` : rootField()}
      ${isHtml ? `<div><button type="button" id="cx-skill" class="btn btn-sm">${cs.useSkill ? "Use the installed instructions" : "Compare instructions"}</button></div>` : ""}`;
  }

  function configRow(c, i) {
    const kind = kindOf();
    const variantKey = kind === "custom" || kind === "decision" ? "system" : kind === "helper" && cs.task.helper.exact_input === undefined ? "template" : cs.useSkill ? "instructions" : null;
    const base = variantKey === "system" ? cs.task.system ?? "" : variantKey === "template" ? cs.task.helper.template : cs.skill?.body ?? "";
    const own = variantKey && c[variantKey] !== undefined;
    const label = variantKey === "system" ? "system prompt" : variantKey === "template" ? "rules" : "instructions";
    const info = modelInfo(c.model);
    return `<section class="config-row">
      <div class="config-fields">
        <label class="field-label">Name<input class="text-input" maxlength="60" data-name="${i}" value="${esc(c.name)}"></label>
        <label class="field-label">Model / account
          <input class="text-input mono" list="cx-models" data-model="${i}" value="${esc(c.model)}" placeholder="type to filter" autocomplete="off" spellcheck="false" ${models().length ? "" : "disabled"}>
          ${c.model && !info ? `<span class="pane-error cx-small">Not an available model.</span>` : info?.subscription ? `<span class="muted cx-small">subscription route</span>` : ""}</label>
        <label class="field-label">Reasoning
          <select class="select-input" data-thinking="${i}">${thinkingOptions(c.model, kind).map(([v, l]) => `<option value="${v}" ${v === c.thinking ? "selected" : ""}>${esc(l)}</option>`).join("")}</select></label>
        <div class="config-actions">
          <button type="button" class="btn btn-sm" data-dup="${i}" ${cs.configs.length >= 4 ? "disabled" : ""}>Duplicate</button>
          <button type="button" class="icon-btn" data-remove="${i}" aria-label="Remove setup ${i + 1}" ${cs.configs.length <= 1 ? "disabled" : ""}>&times;</button>
        </div>
      </div>
      ${variantKey ? `<details class="skill-editor" ${c.open ? "open" : ""} data-variant-box="${i}">
        <summary>${own ? `Own ${label} for this setup` : `Different ${label} for this setup?`} <span class="skill-status">${own ? (c[variantKey] === base ? "same as shared" : "differs") : "uses the shared one"}</span></summary>
        <textarea class="textarea-input mono" data-variant="${i}" spellcheck="false">${esc(own ? c[variantKey] : base)}</textarea>
        ${own ? `<button type="button" class="btn btn-sm" data-unvariant="${i}">Use the shared ${label}</button>` : ""}
      </details>` : ""}
    </section>`;
  }

  function renderEditor() {
    const t = cs.task;
    const kind = kindOf();
    // A model without reasoning runs at off: show and send that.
    for (const c of cs.configs) if (modelInfo(c.model)?.reasoning === false) c.thinking = "off";
    const p = problems();
    const blindOk = totalSetups() > 1;
    ctx.workspace.innerHTML = `
      <datalist id="cx-models">${models().map((m) => `<option value="${esc(m.id)}">${esc(m.display_name)}</option>`).join("")}</datalist>
      <section class="form-card cx-editor">
        ${sourceBlock()}
        ${cs.error ? `<div class="pane-error">${esc(cs.error)}</div>` : ""}
        <label class="field-label">Title (optional)
          <input class="text-input" id="cx-title" maxlength="80" placeholder="${esc(defaultTitle())}" value="${esc(cs.title)}"></label>
        <div class="cx-input">${inputBlock()}</div>
        <label class="field-label">Success criteria <span class="muted cx-small">what a good answer does; shown during review and used by your verdict and the optional judge</span>
          <textarea class="textarea-input" id="cx-criteria" rows="3" placeholder="For example: names the decision, keeps file paths exact, under 6 lines.">${esc(t.criteria)}</textarea></label>
        <div>
          <div class="config-head"><h2>Setups</h2><span class="muted cx-small">${t.baseline?.model ? `Current ZDX setting: <span class="mono">${esc(t.baseline.model)}@${esc(t.baseline.thinking ?? "")}</span>${t.baseline.thinking_source ? ` (${esc(t.baseline.thinking_source)})` : ""}` : "Compare models, reasoning, and wording."}</span></div>
          ${cs.configs.map(configRow).join("")}
          <div class="inline-row runs-footer">
            <button type="button" class="btn btn-sm" id="cx-add" ${cs.configs.length >= 4 ? "disabled" : ""}>+ Add setup</button>
            <span class="repeats-label">Runs per setup</span>
            <div class="segmented" id="cx-repeats" role="radiogroup" aria-label="Runs per setup">
              ${[1, 2, 3, 4].map((n) => `<button type="button" role="radio" aria-checked="${cs.repeats === n}" data-repeats="${n}" class="${cs.repeats === n ? "active" : ""}">${n}</button>`).join("")}
            </div>
          </div>
          <label class="check-row"><input type="checkbox" id="cx-blind" ${cs.blind && blindOk ? "checked" : ""} ${blindOk ? "" : "disabled"}>
            <span>Blind review <span class="muted">Shuffle the results and hide names, models, and measurements until you reveal them.${blindOk ? "" : " Needs two setups."}</span></span></label>
        </div>
        <div class="form-actions cx-actions">
          <span class="muted" id="cx-problem">${esc(p[0] ?? cs.saved ?? "")}</span>
          <button type="button" class="btn" id="cx-save" ${cs.busy ? "disabled" : ""}>${cs.setupId ? "Save setup" : "Save as setup"}</button>
          <button type="button" class="btn btn-primary" id="cx-review" ${p.length ? "disabled" : ""}>Review what is sent</button>
        </div>
      </section>`;
    bindEditor(kind);
  }

  function refreshProblems() {
    const p = problems();
    const el = document.getElementById("cx-problem");
    if (el) el.textContent = p[0] ?? cs.saved ?? "";
    const btn = document.getElementById("cx-review");
    if (btn) btn.disabled = p.length > 0;
  }

  function bindEditor(kind) {
    const t = cs.task;
    const on = (id, fn) => {
      const el = document.getElementById(id);
      if (el) fn(el);
    };
    on("cx-back", (el) => (el.onclick = () => { if (confirm("Leave this draft? Unsaved edits are lost.")) openStart(); }));
    on("cx-title", (el) => (el.oninput = () => (cs.title = el.value)));
    on("cx-criteria", (el) => (el.oninput = () => { t.criteria = el.value; cs.saved = null; }));
    on("cx-system", (el) => (el.oninput = () => { t.system = el.value; markEdited(); }));
    on("cx-user", (el) => (el.oninput = () => { t.user = el.value; markEdited(); refreshProblems(); }));
    on("cx-runtime", (el) => (el.oninput = () => { t.runtime_context = el.value || null; markEdited(); }));
    on("cx-root", (el) => (el.oninput = () => { cs.root = el.value; refreshProblems(); }));
    on("cx-pick", (el) => (el.onclick = async () => {
      try {
        const res = await fetchJson("/api/workspace/pick", { method: "POST", body: JSON.stringify({ current: cs.root }) });
        if (res.path) cs.root = res.path;
      } catch (err) {
        cs.error = err.message;
      }
      render();
    }));
    if (kind === "helper") {
      const h = t.helper;
      on("cx-goal-edit", (el) => (el.oninput = () => { h.goal = el.value; markEdited(); refreshProblems(); }));
      on("cx-template", (el) => (el.oninput = () => { h.template = el.value; markEdited(); }));
      on("cx-template-box", (el) => (el.ontoggle = () => (cs.openTemplate = el.open)));
      on("cx-capabilities", (el) => (el.oninput = () => { h.capabilities = el.value; markEdited(); }));
      on("cx-use-paste", (el) => (el.onclick = () => {
        const text = document.getElementById("cx-paste").value;
        if (!text.trim()) return;
        h.transcript = text;
        t.source = { ...t.source, kind: "manual", fidelity: "new", notes: [...(t.source.notes ?? []), "Transcript pasted by hand."] };
        render();
      }));
      on("cx-clear-transcript", (el) => (el.onclick = () => { h.transcript = ""; render(); }));
      bindImport();
    }
    if (kind === "custom") {
      on("cx-add-text", (el) => (el.onclick = () => {
        t.context.push({ label: `note ${t.context.length + 1}`, kind: "text", content: "", open: true });
        markEdited();
        render();
      }));
      on("cx-add-file", (el) => (el.onchange = async () => {
        for (const file of el.files) {
          const content = await file.text();
          if (content.includes("\u0000")) { cs.error = `${file.name} is not a text file.`; continue; }
          if (content.length > MAX_FILE_CHARS) { cs.error = `${file.name} is too large (1,000,000 characters at most).`; continue; }
          t.context.push({ label: file.name.replace(/[\r\n"<>]/g, " "), kind: "file", content });
        }
        markEdited();
        render();
      }));
      ctx.workspace.querySelectorAll("[data-label]").forEach((el) => {
        el.onclick = (e) => e.preventDefault();
        el.onkeydown = (e) => { if (e.key === " " || e.key === "Enter") e.stopPropagation(); };
        el.oninput = () => { t.context[el.dataset.label].label = el.value; markEdited(); };
      });
      ctx.workspace.querySelectorAll("[data-content]").forEach((el) => (el.oninput = () => { t.context[el.dataset.content].content = el.value; markEdited(); }));
      ctx.workspace.querySelectorAll("[data-item]").forEach((el) => (el.ontoggle = () => (t.context[el.dataset.item].open = el.open)));
      ctx.workspace.querySelectorAll("[data-remove-item]").forEach((el) => (el.onclick = (e) => {
        e.preventDefault();
        t.context.splice(Number(el.dataset.removeItem), 1);
        markEdited();
        render();
      }));
      ctx.workspace.querySelectorAll("[data-tool-mode]").forEach((el) => (el.onclick = () => {
        t.tools.mode = el.dataset.toolMode;
        if (t.tools.mode === "none") t.tools.names = [];
        if (t.tools.mode === "run") t.tools.names = t.tools.names.filter((n) => RUNNABLE.includes(n));
        markEdited();
        render();
      }));
    }
    ctx.workspace.querySelectorAll("[data-tool]").forEach((el) => (el.onchange = () => {
      const name = el.dataset.tool;
      t.tools.names = el.checked ? [...new Set([...t.tools.names, name])] : t.tools.names.filter((n) => n !== name);
      markEdited();
      refreshProblems();
    }));
    on("cx-skill", (el) => (el.onclick = async () => {
      if (cs.useSkill) cs.useSkill = false;
      else {
        try {
          cs.skill ??= await fetchJson("/api/html-skill");
          cs.useSkill = true;
          cs.root = "";
        } catch (err) {
          cs.error = err.message;
        }
      }
      render();
    }));
    ctx.workspace.querySelectorAll("[data-name]").forEach((el) => (el.oninput = () => { cs.configs[el.dataset.name].name = el.value; refreshProblems(); }));
    ctx.workspace.querySelectorAll("[data-model]").forEach((el) => {
      el.onchange = () => {
        const c = cs.configs[el.dataset.model];
        c.model = el.value.trim();
        if (modelInfo(c.model)?.reasoning === false) c.thinking = "off";
        render();
      };
    });
    ctx.workspace.querySelectorAll("[data-thinking]").forEach((el) => (el.onchange = () => (cs.configs[el.dataset.thinking].thinking = el.value)));
    const newName = () => ["Variant 1", "Variant 2", "Variant 3", "Variant 4"].find((n) => !cs.configs.some((c) => c.name.trim().toLowerCase() === n.toLowerCase()));
    ctx.workspace.querySelectorAll("[data-dup]").forEach((el) => (el.onclick = () => {
      cs.configs.push({ ...structuredClone(cs.configs[el.dataset.dup]), name: newName() });
      render();
    }));
    ctx.workspace.querySelectorAll("[data-remove]").forEach((el) => (el.onclick = () => { cs.configs.splice(Number(el.dataset.remove), 1); render(); }));
    on("cx-add", (el) => (el.onclick = () => { cs.configs.push({ name: newName(), model: "", thinking: "" }); render(); }));
    ctx.workspace.querySelectorAll("[data-variant-box]").forEach((el) => (el.ontoggle = () => (cs.configs[el.dataset.variantBox].open = el.open)));
    ctx.workspace.querySelectorAll("[data-variant]").forEach((el) => (el.oninput = () => {
      const k = kindOf();
      const key = k === "custom" || k === "decision" ? "system" : k === "helper" ? "template" : "instructions";
      cs.configs[el.dataset.variant][key] = el.value;
      const summary = el.closest("details").querySelector("summary");
      const label = key === "system" ? "system prompt" : key === "template" ? "rules" : "instructions";
      if (summary) summary.innerHTML = `Own ${label} for this setup <span class="skill-status">edited</span>`;
    }));
    ctx.workspace.querySelectorAll("[data-unvariant]").forEach((el) => (el.onclick = () => {
      const c = cs.configs[el.dataset.unvariant];
      delete c.system;
      delete c.template;
      delete c.instructions;
      render();
    }));
    ctx.workspace.querySelectorAll("[data-repeats]").forEach((el) => (el.onclick = () => { cs.repeats = Number(el.dataset.repeats); render(); }));
    on("cx-blind", (el) => (el.onchange = () => (cs.blind = el.checked)));
    on("cx-save", (el) => (el.onclick = saveSetup));
    on("cx-review", (el) => (el.onclick = review));
  }

  // A reviewed text in full: the first part at once, the rest on request,
  // and the whole text to copy or save. Nothing is clipped from what is sent.
  const SHOWN = 60_000;
  function fullText(sha, label) {
    const text = cs.review.data.texts[sha] ?? "";
    const rest = text.length - SHOWN;
    return `<details class="review-details cx-text"><summary>${label} · ${text.length.toLocaleString("en-US")} chars</summary>
      <div class="cx-text-bar"><span class="mono cx-small muted">sha256 ${esc(sha.slice(0, 12))}</span>
        <button type="button" class="btn btn-sm" data-copy-text="${esc(sha)}">Copy</button>
        <button type="button" class="btn btn-sm" data-save-text="${esc(sha)}">Save as file</button></div>
      <pre class="prompt-pre cx-long" data-text-body="${esc(sha)}">${esc(rest > 0 ? text.slice(0, SHOWN) : text)}</pre>
      ${rest > 0 ? `<button type="button" class="btn btn-sm" data-more-text="${esc(sha)}">Show the other ${rest.toLocaleString("en-US")} characters</button>` : ""}
    </details>`;
  }

  function effortLine(p) {
    const t = p.thinking;
    const asked = t.requested ?? `${t.source}${t.sent ? ` (${t.sent})` : ""}`;
    return `${asked}${t.effective && t.effective !== (t.sent ?? t.requested) ? ` → runs at ${t.effective}` : t.effective ? ` · runs at ${t.effective}` : ""}`;
  }

  // Where a setup goes: the account-qualified model at its destination.
  // The destination hides a path, query, or credentials; the short id
  // tells two hidden addresses apart.
  function routeLine(r) {
    return `<span class="mono">${esc(r.destination)}</span> <span class="muted mono" title="Fingerprint of the full address, which can hold private parts">#${esc(r.destination_id.slice(0, 8))}</span>`;
  }

  function payloadBlock(p, shared, taskFidelity) {
    const tools = p.tools.mode === "none" || !p.tools.names.length ? "none"
      : `${p.tools.mode === "native" ? "role tools, run for real" : p.tools.mode === "offer" ? "offered, never run" : "run for real"}: ${p.tools.names.join(", ")}`;
    return `<li class="cx-payload">
      <div class="cx-payload-head"><strong>${esc(p.name)}</strong><span class="mono">${esc(p.route.model)}</span>
        ${p.fidelity !== taskFidelity ? fidelityChip({ fidelity: p.fidelity }) : ""}</div>
      <div class="cx-small">Sent to: ${routeLine(p.route)}${p.route.account ? ` · account <span class="mono">${esc(p.route.account)}</span>` : ""}</div>
      <div class="cx-small">Effort: ${esc(effortLine(p))}</div>
      <div class="cx-small">Tools: ${esc(tools)}</div>
      <div class="mono cx-small cx-flags">${esc(p.flags.join(" "))}</div>
      ${shared.system ? "" : p.system ? fullText(p.system, "System prompt") : `<div class="cx-small">System prompt: none</div>`}
      ${shared.user ? "" : fullText(p.user, "Messages")}
      ${shared.tools || !p.tool_defs ? "" : fullText(p.tool_defs, `Tool definitions (${p.tools.names.length})`)}
      ${p.added_by_route.map((a) => `<details class="review-details"><summary>Added by the route: ${esc(a.label)}</summary><pre class="prompt-pre cx-long">${esc(a.text)}</pre></details>`).join("")}
    </li>`;
  }

  // What differs between setups, so the reader knows what the comparison isolates.
  function varied(ps) {
    if (ps.length < 2) return "";
    const factors = [
      ["model", ps.map((p) => p.route.model)],
      ["destination", ps.map((p) => p.route.destination_id)],
      ["effort", ps.map((p) => p.thinking.effective ?? "")],
      ["system prompt", ps.map((p) => p.system ?? "")],
      ["input", ps.map((p) => p.user)],
      ["tools", ps.map((p) => p.tool_defs ?? "")],
    ].filter(([, values]) => new Set(values).size > 1).map(([label]) => label);
    return `<div class="variant-note">${factors.length ? `Varied: ${factors.join(", ")}.${factors.length > 1 ? " This comparison cannot isolate a single cause." : ""}` : "Identical settings. Only the names differ."}</div>`;
  }

  function workspaceBlock(d, kind) {
    const w = d.workspace;
    const runs = d.payloads.some((p) => p.tools.mode === "run" || p.tools.mode === "native");
    if (!runs) return "";
    if (w.mode === "root") {
      return `<div class="variant-note cx-risk"><strong>Start folder: <span class="mono">${esc(w.root)}</span></strong>
        <br>Your real folder, not a copy.${w.write_tools.length ? ` ${esc(w.write_tools.join(", "))} can change files in it. Trials run one at a time, so a later trial sees what an earlier one changed.` : " The tools sent here do not write files."}
        <br>Not a sandbox: tools can read files outside this folder${kind === "role" ? ", and role tools can reach other services" : ""}.</div>`;
    }
    return `<div class="variant-note">${w.mode === "trial-folder" ? "Each trial starts in its own folder with a private copy of the instructions." : "Each trial starts in its own new empty folder in the private store."}
      Not a sandbox: shell and file tools can reach anything you can.</div>`;
  }

  function renderReview() {
    const rv = cs.review;
    const t = cs.task;
    const d = rv.data;
    const kind = kindOf();
    let body = "";
    if (rv.loading) body = `<p role="status" class="muted">Building the exact input with ZDX…</p>`;
    else if (!d) body = `<div class="pane-error">${esc(rv.error ?? "Could not build the input.")}</div>`;
    else {
      const ps = d.payloads;
      const same = (key) => ps.every((p) => p[key] === ps[0][key]);
      const shared = { system: same("system"), user: same("user"), tools: same("tool_defs") };
      const total = ps.length * cs.repeats;
      const runsTools = ps.some((p) => p.tools.mode === "run" || p.tools.mode === "native");
      const offers = ps.some((p) => p.tools.mode === "offer");
      const original = d.reference;
      const placeholders = Object.values(d.texts).some((text) => /<(root|run home|thread)>/.test(text));
      const risk = d.workspace.mode === "root" && d.workspace.write_tools.length
        ? ` Tools can change files in ${d.workspace.root}, your real folder.`
        : runsTools ? " Tools run for real; they can read files and reach other services." : offers ? " Tools are offered only; no tool runs." : " No tools.";
      body = `
        <div class="review-head"><h2 class="review-title">${total} run${total > 1 ? "s" : ""}${cs.repeats > 1 ? ` (${ps.length} setups × ${cs.repeats})` : ""}${original ? " + the original answer" : ""}</h2>
          ${fidelityChip(d.task.source)}<span class="mono review-folder">${esc(PRESETS[t.preset].name)}${cs.blind && totalSetups() > 1 ? " · blind review" : ""}</span></div>
        ${varied(ps)}
        ${d.notes.map((n) => `<div class="variant-note warn">${esc(n)}</div>`).join("")}
        ${d.task.source.notes?.length ? `<ul class="cx-notes">${d.task.source.notes.map((n) => `<li>${esc(n)}</li>`).join("")}</ul>` : ""}
        ${workspaceBlock(d, kind)}
        <h3 class="cx-review-h">What ZDX sends${ps.length > 1 ? " (shared parts once)" : ""}</h3>
        ${shared.system ? ps[0].system ? fullText(ps[0].system, kind === "role" ? "System prompt (the role, rendered now)" : "System prompt") : `<p class="cx-small muted">No system prompt.</p>` : ""}
        ${shared.user ? fullText(ps[0].user, kind === "helper" ? "Helper input" : "Messages") : ""}
        ${shared.tools && ps[0].tool_defs ? fullText(ps[0].tool_defs, `Tool definitions (${ps[0].tools.names.length})`) : ""}
        <ul class="review-runs cx-payloads">${ps.map((p) => payloadBlock(p, shared, d.task.source.fidelity)).join("")}</ul>
        <p class="cx-small muted">Provider routes reformat this input for their own API (message roles, tool name case, cache markers).
          ${placeholders ? "<span class=\"mono\">&lt;root&gt;</span>, <span class=\"mono\">&lt;run home&gt;</span> and <span class=\"mono\">&lt;thread&gt;</span> stand for each trial's own folder, private home and thread. " : ""}
          Each trial checks that ZDX would send exactly this, with the same account and address, before it contacts a provider. A change since this review stops it with nothing sent.</p>
        ${t.criteria ? `<details class="review-details"><summary>Success criteria</summary><pre class="prompt-pre">${esc(t.criteria)}</pre></details>` : ""}
        ${t.source.original_answer !== undefined || original ? `<label class="check-row"><input type="checkbox" id="cx-original" ${cs.includeOriginal ? "checked" : ""}><span>Compare with the original answer <span class="muted">Shown as one more result; nothing is sent for it.</span></span></label>` : ""}
        ${original ? fullText(original.text, "Original answer") : ""}
        ${original ? original.input
          ? `${original.input.system ? fullText(original.input.system, "Original system prompt") : ""}
            ${fullText(original.input.user, "Original input it replied to (saved at import; the judge reads this for it)")}
            ${original.input.notes.map((n) => `<p class="cx-small muted">${esc(n)}</p>`).join("")}`
          : `<p class="cx-small muted">The input the original answer replied to was not saved with this replay, so the judge will skip the original answer.</p>` : ""}
        <label class="check-row"><input type="checkbox" id="cx-capture" ${cs.capture ? "checked" : ""}>
          <span>Save requests locally <span class="muted">Optional. Keeps each request body ZDX sends and raw provider errors, which show the effort the provider was asked for. May store private text.</span></span></label>
        <label class="check-row confirm-row"><input type="checkbox" id="cx-confirm" ${rv.confirmed ? "checked" : ""}>
          <span>Send the input above to ${d.routes.map((r) => `<span class="mono">${esc(r.model)}</span> at <span class="mono">${esc(r.destination)}</span>`).join(", ")}.${esc(risk)}</span></label>
        <details class="review-details"><summary>How it runs</summary><ul class="review-notes">
          <li>Each run is a fresh <span class="mono">zdx exec</span> with a private home: no thread, memory, or index of yours is written.</li>
          ${kind === "helper" ? `<li>Same flags as the production helper child: <span class="mono">--no-system-prompt --no-tools</span>, at the helper's effort.</li>` : ""}
          ${kind === "decision" ? `<li><span class="mono">--stop-at-tool-calls</span>: the run ends at the first response that calls tools. No worker starts and no Telegram message is sent.</li>` : ""}
          ${kind === "custom" || kind === "decision" ? `<li><span class="mono">--no-background-commands</span>: only the listed tools are sent, and bash runs in the foreground.</li>` : ""}
          <li>"Runs at" is the effort ZDX resolves. Some routes send fewer levels than ZDX has; only saved requests show what the provider received.</li>
          <li>Runs for one model go one after another; different models can overlap. Providers may share caches.</li>
          ${original ? `<li>The original answer is shown as is; its timing, tokens, and effort were not saved.</li>` : ""}
        </ul></details>
        ${rv.error ? `<div class="pane-error">${esc(rv.error)}</div>` : ""}`;
    }
    ctx.workspace.innerHTML = `<section class="form-card review-card cx-review">
      ${body}
      <div class="form-actions">
        <button type="button" class="btn" id="cx-edit">Back to edit</button>
        ${d ? `<button type="button" class="btn btn-primary" id="cx-launch" ${rv.confirmed && !rv.launching ? "" : "disabled"}>${rv.launching ? "Launching…" : "Launch"}</button>` : ""}
      </div>
    </section>`;
    const on = (id, fn) => {
      const el = document.getElementById(id);
      if (el) fn(el);
    };
    on("cx-edit", (el) => (el.onclick = () => { cs.step = "edit"; cs.review = null; render(); }));
    // Both change what is stored or shown, so the review is built again.
    on("cx-capture", (el) => (el.onchange = () => { cs.capture = el.checked; review(); }));
    on("cx-original", (el) => (el.onchange = () => { cs.includeOriginal = el.checked; review(); }));
    on("cx-confirm", (el) => (el.onchange = () => {
      rv.confirmed = el.checked;
      const go = document.getElementById("cx-launch");
      if (go) go.disabled = !rv.confirmed || rv.launching;
    }));
    on("cx-launch", (el) => (el.onclick = launch));
    const textOf = (sha) => d?.texts[sha] ?? "";
    ctx.workspace.querySelectorAll("[data-more-text]").forEach((el) => (el.onclick = () => {
      const pre = el.parentElement.querySelector("[data-text-body]");
      pre.textContent = textOf(el.dataset.moreText);
      el.remove();
    }));
    ctx.workspace.querySelectorAll("[data-copy-text]").forEach((el) => (el.onclick = async () => {
      try {
        await navigator.clipboard.writeText(textOf(el.dataset.copyText));
        el.textContent = "Copied";
      } catch {
        el.textContent = "Copy failed";
      }
      setTimeout(() => (el.textContent = "Copy"), 1400);
    }));
    ctx.workspace.querySelectorAll("[data-save-text]").forEach((el) => (el.onclick = () => {
      const url = URL.createObjectURL(new Blob([textOf(el.dataset.saveText)], { type: "text/plain" }));
      const a = document.createElement("a");
      a.href = url;
      a.download = `eval-input-${el.dataset.saveText.slice(0, 12)}.txt`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    }));
  }

  return {
    openStart,
    openFromCase,
    render,
    active: () => cs !== null,
    close: () => { cs = null; },
  };
}
