(() => {
  "use strict";

  const ENGINES = ["ha", "marge", "forth"];
  const ENGINE_META = {
    ha: { name: "Home Assistant", short: "HA", color: "#f0883e" },
    marge: { name: "Marge (Rust)", short: "Marge", color: "#3fb950" },
    forth: { name: "Marge-Forth", short: "Forth", color: "#39c5cf" },
  };

  const DEFAULT_ENTITY_ORDER = [
    "binary_sensor.hall_motion",
    "binary_sensor.front_door",
    "sensor.porch_temp",
    "switch.hall_lamp",
    "switch.porch_fan",
    "automation.hall_motion_lamp",
    "automation.porch_overheat_fan",
  ];

  // =========================================================================
  // Application State
  // =========================================================================

  const state = {
    mode: "race",
    haVersion: null,
    binarySizes: {
      ha: { label: "~420 MB venv", bytes: 440000000 },
      marge: { label: "6.1 MB ELF", bytes: 6396313 },
      forth: { label: "42 KB ELF", bytes: 43008 },
    },
    scenarios: [],
    selectedScenarioId: null,
    memScale: "linear",
    latScale: "linear",
    inspectorView: "split",
    hoveredStepIdx: null,

    race: {
      running: false,
      completed: false,
      eventSource: null,
      stepCount: 0,
      results: { ha: null, marge: null, forth: null },
      live: {
        ha: { phase: "idle", stepIndex: -1, boot_ms: null, rss_mb: null, latencies: [] },
        marge: { phase: "idle", stepIndex: -1, boot_ms: null, rss_mb: null, latencies: [] },
        forth: { phase: "idle", stepIndex: -1, boot_ms: null, rss_mb: null, latencies: [] },
      },
      steps: [],
      rafPending: false,
    },

    sandbox: {
      status: "stopped", // stopped | starting | running | error
      busy: false,
      bootTimerId: null,
      bootStartedAt: 0,
      engines: { ha: null, marge: null, forth: null },
      yaml: "",
      forth_listing: "",
      forth_compile: null,
      lastBurst: null,
      log: [],
      rulesOpen: false,
      tempPending: null,
      tempInFlight: false,
    },
  };

  // =========================================================================
  // Safe DOM & SVG Helpers (zero innerHTML)
  // =========================================================================

  const $ = (id) => document.getElementById(id);

  function clearEl(node) {
    while (node && node.firstChild) {
      node.removeChild(node.firstChild);
    }
  }

  function el(tag, attrs = {}, children = []) {
    const node = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs)) {
      if (v === null || v === undefined) continue;
      if (k === "class") {
        node.className = v;
      } else if (k === "text") {
        node.textContent = String(v);
      } else if (k === "style" && typeof v === "object") {
        Object.assign(node.style, v);
      } else if (k.startsWith("on") && typeof v === "function") {
        node.addEventListener(k.slice(2).toLowerCase(), v);
      } else if (k === "dataset" && typeof v === "object") {
        for (const [dk, dv] of Object.entries(v)) {
          node.dataset[dk] = String(dv);
        }
      } else {
        node.setAttribute(k, String(v));
      }
    }
    const list = Array.isArray(children) ? children : [children];
    for (const child of list) {
      if (child === null || child === undefined) continue;
      if (typeof child === "string" || typeof child === "number") {
        node.appendChild(document.createTextNode(String(child)));
      } else {
        node.appendChild(child);
      }
    }
    return node;
  }

  function svgEl(tag, attrs = {}, children = []) {
    const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
    for (const [k, v] of Object.entries(attrs)) {
      if (v === null || v === undefined) continue;
      if (k === "text") {
        node.textContent = String(v);
      } else {
        node.setAttribute(k, String(v));
      }
    }
    const list = Array.isArray(children) ? children : [children];
    for (const child of list) {
      if (child === null || child === undefined) continue;
      if (typeof child === "string" || typeof child === "number") {
        node.appendChild(document.createTextNode(String(child)));
      } else {
        node.appendChild(child);
      }
    }
    return node;
  }

  // =========================================================================
  // Numeric Formatters
  // =========================================================================

  function isNum(v) {
    return typeof v === "number" && Number.isFinite(v);
  }

  function fmtMs(ms) {
    if (!isNum(ms)) return "—";
    if (ms < 0.05) return `${Math.round(ms * 1000)} µs`;
    if (ms < 10) return `${ms.toFixed(2)} ms`;
    if (ms < 1000) return `${ms.toFixed(1)} ms`;
    return `${(ms / 1000).toFixed(2)} s`;
  }

  function fmtBoot(ms) {
    if (!isNum(ms)) return "—";
    if (ms < 10) return `${ms.toFixed(2)} ms`;
    if (ms < 1000) return `${ms.toFixed(1)} ms`;
    return `${(ms / 1000).toFixed(2)} s`;
  }

  function fmtMb(mb) {
    if (!isNum(mb)) return "—";
    if (mb < 0.1) return `${(mb * 1024).toFixed(1)} KB`;
    if (mb < 10) return `${mb.toFixed(2)} MB`;
    return `${mb.toFixed(1)} MB`;
  }

  function fmtBytes(bytes) {
    if (!isNum(bytes)) return "—";
    if (bytes < 1024) return `${Math.round(bytes)} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
    return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  }

  function fmtRatio(larger, smaller) {
    if (!isNum(larger) || !isNum(smaller) || larger <= 0 || smaller <= 0) return null;
    const r = larger / smaller;
    if (r >= 10000) return `${Math.round(r).toLocaleString("en-US")}×`;
    if (r >= 100) return `${Math.round(r)}×`;
    if (r >= 10) return `${r.toFixed(1)}×`;
    return `${r.toFixed(2)}×`;
  }

  function fmtTimeNow() {
    const d = new Date();
    const pad = (n) => String(n).padStart(2, "0");
    return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  }

  function percentile(sorted, p) {
    if (!sorted.length) return null;
    const idx = Math.min(sorted.length - 1, Math.max(0, Math.floor((sorted.length - 1) * p)));
    return sorted[idx];
  }

  // =========================================================================
  // Banner & Global Status
  // =========================================================================

  function showBanner(msg) {
    $("bench-banner-msg").textContent = msg;
    $("bench-banner").classList.remove("is-hidden");
  }

  function hideBanner() {
    $("bench-banner").classList.add("is-hidden");
  }

  function updateGlobalActivityDot() {
    const dot = $("global-activity-dot");
    dot.classList.remove("is-active", "is-live", "is-error");
    if (state.race.running || state.sandbox.status === "starting" || state.sandbox.busy) {
      dot.classList.add("is-active");
      dot.title = "Active benchmark or engine operation in progress";
    } else if (state.sandbox.status === "running") {
      dot.classList.add("is-live");
      dot.title = "Live 3-Engine House running";
    } else if (state.sandbox.status === "error") {
      dot.classList.add("is-error");
      dot.title = "Engine error";
    } else {
      dot.title = "Bench idle";
    }
  }

  // =========================================================================
  // Safe Syntax Highlighters (DOM text nodes only)
  // =========================================================================

  function renderYamlCode(preEl, text) {
    clearEl(preEl);
    if (!text) {
      preEl.appendChild(el("span", { class: "tok-comment", text: "# No YAML loaded for this scenario" }));
      return;
    }
    const lines = String(text).split("\n");
    const frag = document.createDocumentFragment();
    lines.forEach((line, idx) => {
      if (idx > 0) frag.appendChild(document.createTextNode("\n"));
      const trimmed = line.trim();
      if (trimmed.startsWith("#")) {
        frag.appendChild(el("span", { class: "tok-comment", text: line }));
        return;
      }
      const match = line.match(/^(\s*(?:-\s+)?)([A-Za-z0-9_.-]+)(\s*:\s*)(.*)$/);
      if (match) {
        const [, prefix, key, colon, rest] = match;
        if (prefix) frag.appendChild(document.createTextNode(prefix));
        frag.appendChild(el("span", { class: "tok-key", text: key }));
        frag.appendChild(document.createTextNode(colon));
        if (rest) {
          appendYamlValue(frag, rest);
        }
      } else {
        frag.appendChild(document.createTextNode(line));
      }
    });
    preEl.appendChild(frag);
  }

  function appendYamlValue(frag, val) {
    // Split inline comment if outside quotes
    const hashIdx = val.indexOf(" #");
    let main = val;
    let comment = "";
    if (hashIdx >= 0 && !val.startsWith('"') && !val.startsWith("'")) {
      main = val.slice(0, hashIdx);
      comment = val.slice(hashIdx);
    }
    const trimmed = main.trim();
    if (/^["'].*["']$/.test(trimmed)) {
      frag.appendChild(el("span", { class: "tok-str", text: main }));
    } else if (/^-?\d+(\.\d+)?$/.test(trimmed) || /^(true|false|on|off|null)$/i.test(trimmed)) {
      frag.appendChild(el("span", { class: "tok-num", text: main }));
    } else {
      frag.appendChild(document.createTextNode(main));
    }
    if (comment) {
      frag.appendChild(el("span", { class: "tok-comment", text: comment }));
    }
  }

  function renderForthCode(preEl, text) {
    clearEl(preEl);
    if (!text) {
      preEl.appendChild(el("span", { class: "tok-comment", text: "\\ No compiled Forth listing available" }));
      return;
    }
    const lines = String(text).split("\n");
    const frag = document.createDocumentFragment();
    lines.forEach((line, idx) => {
      if (idx > 0) frag.appendChild(document.createTextNode("\n"));
      const trimmed = line.trim();
      if (trimmed.startsWith("\\") || trimmed.startsWith("#")) {
        frag.appendChild(el("span", { class: "tok-comment", text: line }));
        return;
      }
      // Split trailing \ comment
      const commentIdx = line.search(/(?:^|\s)\\\s/);
      const codePart = commentIdx >= 0 ? line.slice(0, commentIdx) : line;
      const commentPart = commentIdx >= 0 ? line.slice(commentIdx) : "";

      // Tokenize codePart preserving whitespace and quoted strings
      const tokenRe = /("(?:[^"\\]|\\.)*"|\S+|\s+)/g;
      let m;
      let expectDefName = false;
      while ((m = tokenRe.exec(codePart)) !== null) {
        const tok = m[0];
        if (/^\s+$/.test(tok)) {
          frag.appendChild(document.createTextNode(tok));
          continue;
        }
        if (expectDefName) {
          frag.appendChild(el("span", { class: "tok-def", text: tok }));
          expectDefName = false;
          continue;
        }
        if (tok === ":") {
          frag.appendChild(el("span", { class: "tok-def", text: tok }));
          expectDefName = true;
        } else if (tok === ";" || tok === "IF" || tok === "ELSE" || tok === "THEN" || tok === "EXIT") {
          frag.appendChild(el("span", { class: "tok-op", text: tok }));
        } else if (tok.startsWith('"') && tok.endsWith('"')) {
          frag.appendChild(el("span", { class: "tok-str", text: tok }));
        } else if (/^-?\d+(\.\d+)?$/.test(tok) || /^0x[0-9a-fA-F]+$/.test(tok)) {
          frag.appendChild(el("span", { class: "tok-num", text: tok }));
        } else if (/^[A-Z0-9_]+[!@?=<>]+$/.test(tok) || tok.startsWith("S\"") || tok.endsWith("!")) {
          frag.appendChild(el("span", { class: "tok-key", text: tok }));
        } else {
          frag.appendChild(document.createTextNode(tok));
        }
      }
      if (commentPart) {
        frag.appendChild(el("span", { class: "tok-comment", text: commentPart }));
      }
    });
    preEl.appendChild(frag);
  }

  // =========================================================================
  // Mode Switching
  // =========================================================================

  function switchMode(mode) {
    state.mode = mode;
    const isRace = mode === "race";
    $("tab-race").classList.toggle("is-active", isRace);
    $("tab-race").setAttribute("aria-selected", String(isRace));
    $("tab-sandbox").classList.toggle("is-active", !isRace);
    $("tab-sandbox").setAttribute("aria-selected", String(!isRace));

    $("view-race").classList.toggle("is-hidden", !isRace);
    $("view-sandbox").classList.toggle("is-hidden", isRace);

    if (!isRace) {
      fetchSandboxState();
    } else {
      renderLatencyChart();
    }
  }

  // =========================================================================
  // MODE 1: SCENARIO RACE — Data Loading & Scenario Selection
  // =========================================================================

  function getSelectedScenario() {
    return state.scenarios.find((s) => s.id === state.selectedScenarioId) || null;
  }

  async function loadScenarios() {
    try {
      const resp = await fetch("/api/scenarios");
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();

      if (data.ha_version) {
        state.haVersion = data.ha_version;
        $("oracle-version-readout").textContent = `homeassistant==${data.ha_version}`;
      }
      if (data.binary_sizes) {
        state.binarySizes = { ...state.binarySizes, ...data.binary_sizes };
      }
      state.scenarios = Array.isArray(data.scenarios) ? data.scenarios : [];

      const select = $("scenario-select");
      clearEl(select);
      if (state.scenarios.length === 0) {
        select.appendChild(el("option", { value: "", text: "No scenarios available" }));
        return;
      }

      state.scenarios.forEach((sc) => {
        const countStr = isNum(sc.step_count) ? ` (${sc.step_count} steps)` : "";
        select.appendChild(el("option", {
          value: sc.id,
          text: `${sc.title || sc.id}${countStr}`,
        }));
      });

      selectScenario(state.scenarios[0].id);
    } catch (err) {
      showBanner(`Failed to load /api/scenarios: ${err.message}`);
    }
  }

  function selectScenario(scenarioId) {
    if (state.race.running) {
      abortRace();
    }
    state.selectedScenarioId = scenarioId;
    $("scenario-select").value = scenarioId;
    const sc = getSelectedScenario();
    if (!sc) return;

    $("scenario-desc").textContent = sc.description || sc.id;
    renderYamlCode($("code-yaml"), sc.yaml);
    renderForthCode($("code-forth"), sc.forth_listing);
    renderRomBreakdown(sc.forth_compile);

    // Reset race state then hydrate from cached result if present
    resetRaceState(sc.step_count || 0);

    if (sc.cached) {
      hydrateFromCached(sc.cached);
    } else {
      renderAllRaceViews();
    }
  }

  function resetRaceState(stepCount) {
    state.race.stepCount = stepCount;
    state.race.results = { ha: null, marge: null, forth: null };
    state.race.steps = [];
    state.hoveredStepIdx = null;
    ENGINES.forEach((eng) => {
      state.race.live[eng] = {
        phase: "idle",
        stepIndex: -1,
        boot_ms: null,
        rss_mb: null,
        latencies: [],
        message: "",
      };
    });
  }

  function hydrateFromCached(cached) {
    const results = cached.results || cached;
    ENGINES.forEach((eng) => {
      if (results[eng]) {
        state.race.results[eng] = results[eng];
        state.race.live[eng].phase = "done";
        state.race.live[eng].boot_ms = results[eng].boot_ms;
        state.race.live[eng].rss_mb = results[eng].rss_mb;
      }
    });
    if (Array.isArray(cached.steps)) {
      state.race.steps = cached.steps.map((s, idx) => ({
        step_index: isNum(s.step_index) ? s.step_index : idx,
        step_id: s.step_id || `step_${idx}`,
        kind: s.kind || "mqtt",
        ha_ms: isNum(s.ha_ms) ? s.ha_ms : null,
        marge_ms: isNum(s.marge_ms) ? s.marge_ms : null,
        forth_ms: isNum(s.forth_ms) ? s.forth_ms : null,
      }));
      if (state.race.steps.length > state.race.stepCount) {
        state.race.stepCount = state.race.steps.length;
      }
      ENGINES.forEach((eng) => {
        if (state.race.results[eng]) {
          state.race.live[eng].stepIndex = state.race.stepCount - 1;
        }
      });
    }
    renderAllRaceViews();
  }

  // =========================================================================
  // MODE 1: SCENARIO RACE — SSE Execution
  // =========================================================================

  function toggleRace() {
    if (state.race.running) {
      abortRace();
      return;
    }
    startRace();
  }

  function abortRace() {
    if (state.race.eventSource) {
      state.race.eventSource.close();
      state.race.eventSource = null;
    }
    state.race.running = false;
    updateRaceButton();
    updateGlobalActivityDot();
  }

  function startRace() {
    const sc = getSelectedScenario();
    if (!sc) return;
    hideBanner();

    resetRaceState(sc.step_count || 0);
    state.race.running = true;
    state.race.completed = false;
    ENGINES.forEach((eng) => {
      state.race.live[eng].phase = "booting";
    });
    updateRaceButton();
    updateGlobalActivityDot();
    renderAllRaceViews();

    const url = `/api/race?scenario=${encodeURIComponent(sc.id)}`;
    const es = new EventSource(url);
    state.race.eventSource = es;

    es.addEventListener("start", (ev) => {
      const data = safeJson(ev.data);
      if (!data) return;
      if (isNum(data.step_count)) {
        state.race.stepCount = data.step_count;
      }
      scheduleRaceRender();
    });

    es.addEventListener("engine_status", (ev) => {
      const data = safeJson(ev.data);
      if (!data || !state.race.live[data.engine]) return;
      const live = state.race.live[data.engine];
      if (data.phase) live.phase = data.phase;
      if (isNum(data.boot_ms)) live.boot_ms = data.boot_ms;
      if (isNum(data.rss_mb)) live.rss_mb = data.rss_mb;
      if (data.message) live.message = data.message;
      scheduleRaceRender();
    });

    es.addEventListener("step", (ev) => {
      const data = safeJson(ev.data);
      if (!data || !state.race.live[data.engine]) return;
      const eng = data.engine;
      const live = state.race.live[eng];
      live.phase = "running";
      if (isNum(data.step_count) && data.step_count > 0) {
        state.race.stepCount = data.step_count;
      }
      if (isNum(data.step_index)) {
        live.stepIndex = Math.max(live.stepIndex, data.step_index);
      }
      if (isNum(data.rss_mb)) live.rss_mb = data.rss_mb;
      if (isNum(data.latency_ms)) live.latencies.push(data.latency_ms);

      const idx = isNum(data.step_index) ? data.step_index : state.race.steps.length;
      while (state.race.steps.length <= idx) {
        state.race.steps.push({
          step_index: state.race.steps.length,
          step_id: `step_${state.race.steps.length}`,
          kind: "mqtt",
          ha_ms: null,
          marge_ms: null,
          forth_ms: null,
        });
      }
      const row = state.race.steps[idx];
      if (data.step_id) row.step_id = data.step_id;
      if (data.kind) row.kind = data.kind;
      if (isNum(data.latency_ms)) {
        row[`${eng}_ms`] = data.latency_ms;
      }
      scheduleRaceRender();
    });

    es.addEventListener("engine_done", (ev) => {
      const data = safeJson(ev.data);
      if (!data || !state.race.live[data.engine]) return;
      const eng = data.engine;
      state.race.results[eng] = data;
      const live = state.race.live[eng];
      live.phase = data.verdict === "ERROR" ? "error" : "done";
      if (isNum(data.boot_ms)) live.boot_ms = data.boot_ms;
      if (isNum(data.rss_mb)) live.rss_mb = data.rss_mb;
      if (state.race.stepCount > 0 && data.verdict !== "ERROR") {
        live.stepIndex = state.race.stepCount - 1;
      }
      scheduleRaceRender();
    });

    es.addEventListener("complete", (ev) => {
      state.race.completed = true;
      es.close();
      state.race.eventSource = null;
      state.race.running = false;

      const data = safeJson(ev.data);
      if (data) {
        if (data.results) {
          ENGINES.forEach((eng) => {
            if (data.results[eng]) {
              state.race.results[eng] = data.results[eng];
              state.race.live[eng].phase = data.results[eng].verdict === "ERROR" ? "error" : "done";
            }
          });
        }
        if (Array.isArray(data.steps) && data.steps.length > 0) {
          state.race.steps = data.steps.map((s, idx) => ({
            step_index: isNum(s.step_index) ? s.step_index : idx,
            step_id: s.step_id || `step_${idx}`,
            kind: s.kind || "mqtt",
            ha_ms: isNum(s.ha_ms) ? s.ha_ms : null,
            marge_ms: isNum(s.marge_ms) ? s.marge_ms : null,
            forth_ms: isNum(s.forth_ms) ? s.forth_ms : null,
          }));
        }
        // Store client-side cache on scenario object
        const curSc = getSelectedScenario();
        if (curSc && (!data.scenario || data.scenario === curSc.id)) {
          curSc.cached = { results: { ...state.race.results }, steps: state.race.steps.slice() };
        }
      }
      updateRaceButton();
      updateGlobalActivityDot();
      renderAllRaceViews();
    });

    es.addEventListener("error", (ev) => {
      // Custom SSE error event with payload
      if (ev && ev.data) {
        const data = safeJson(ev.data);
        showBanner(data && data.message ? data.message : "Race stream reported an error.");
        state.race.completed = true;
        es.close();
        state.race.eventSource = null;
        state.race.running = false;
        updateRaceButton();
        updateGlobalActivityDot();
      }
    });

    es.onerror = () => {
      if (state.race.completed) return;
      es.close();
      state.race.eventSource = null;
      state.race.running = false;
      updateRaceButton();
      updateGlobalActivityDot();
      showBanner("Lost connection to /api/race event stream.");
    };
  }

  function safeJson(raw) {
    try {
      return JSON.parse(raw);
    } catch {
      return null;
    }
  }

  function scheduleRaceRender() {
    if (state.race.rafPending) return;
    state.race.rafPending = true;
    requestAnimationFrame(() => {
      state.race.rafPending = false;
      renderAllRaceViews();
    });
  }

  function updateRaceButton() {
    const btn = $("btn-run-race");
    const label = $("race-btn-label");
    if (state.race.running) {
      btn.classList.add("is-running");
      label.textContent = "Abort Race";
    } else {
      btn.classList.remove("is-running");
      label.textContent = "Run 3-Way Race";
    }
  }

  // =========================================================================
  // MODE 1: Renderers
  // =========================================================================

  function renderAllRaceViews() {
    renderRaceEngineCards();
    renderFootprintBars();
    renderLatencyChart();
    renderStepTable();
  }

  function setStatusTag(node, text, kind) {
    node.textContent = text;
    node.className = `status-tag status-${kind} mono`;
  }

  function renderRaceEngineCards() {
    const sc = getSelectedScenario();
    const haRes = state.race.results.ha;
    const haLive = state.race.live.ha;
    const haBoot = haRes ? haRes.boot_ms : haLive.boot_ms;
    const haRss = haRes ? haRes.rss_mb : haLive.rss_mb;
    const haMed = haRes ? haRes.median_ms : null;

    ENGINES.forEach((eng) => {
      const res = state.race.results[eng];
      const live = state.race.live[eng];
      const total = state.race.stepCount || (sc ? sc.step_count : 0) || 0;

      // Verdict / status tag
      const verdictEl = $(`${eng}-verdict`);
      const phaseEl = $(`${eng}-phase-text`);
      if (res) {
        const v = String(res.verdict || "MATCH").toUpperCase();
        if (v === "MATCH") {
          setStatusTag(verdictEl, eng === "ha" ? "ORACLE" : "MATCH", "match");
          phaseEl.textContent = isNum(res.total_ms) ? `Completed in ${fmtBoot(res.total_ms)}` : "Completed";
        } else if (v === "DIFF") {
          setStatusTag(verdictEl, `DIFF (${res.diff_count || "?"})`, "diff");
          phaseEl.textContent = "Diverged from oracle";
        } else {
          setStatusTag(verdictEl, "ERROR", "error");
          phaseEl.textContent = live.message || "Execution failed";
        }
      } else if (live.phase === "booting") {
        setStatusTag(verdictEl, "BOOTING", "booting");
        phaseEl.textContent = live.message || "Starting process…";
      } else if (live.phase === "running") {
        setStatusTag(verdictEl, "RUNNING", "running");
        phaseEl.textContent = "Executing scenario…";
      } else if (live.phase === "error") {
        setStatusTag(verdictEl, "ERROR", "error");
        phaseEl.textContent = live.message || "Error";
      } else {
        setStatusTag(verdictEl, "IDLE", "idle");
        phaseEl.textContent = "Ready";
      }

      // Progress bar
      const completedSteps = res && res.verdict !== "ERROR"
        ? total
        : Math.max(0, live.stepIndex + 1);
      const pct = total > 0 ? Math.min(100, (completedSteps / total) * 100) : 0;
      $(`${eng}-progress`).style.width = `${pct.toFixed(1)}%`;
      $(`${eng}-step-progress`).textContent = total > 0 ? `${completedSteps} / ${total}` : "0 / —";

      // Boot time
      const bootMs = res ? res.boot_ms : live.boot_ms;
      $(`${eng}-boot`).textContent = fmtBoot(bootMs);
      const bootSub = $(`${eng}-boot-sub`);
      if (eng === "ha") {
        bootSub.textContent = isNum(bootMs) ? "reference baseline" : "baseline";
      } else {
        const r = fmtRatio(haBoot, bootMs);
        bootSub.textContent = r ? `${r} faster boot` : "—";
      }

      // RSS
      const rssMb = res ? res.rss_mb : live.rss_mb;
      const peakMb = res ? res.peak_rss_mb : null;
      $(`${eng}-rss`).textContent = fmtMb(rssMb);
      const rssSub = $(`${eng}-rss-sub`);
      if (eng === "ha") {
        rssSub.textContent = isNum(peakMb) ? `peak ${fmtMb(peakMb)}` : "peak —";
      } else {
        const r = fmtRatio(haRss, rssMb);
        if (r && isNum(peakMb)) {
          rssSub.textContent = `${r} smaller · peak ${fmtMb(peakMb)}`;
        } else if (r) {
          rssSub.textContent = `${r} smaller RSS`;
        } else {
          rssSub.textContent = isNum(peakMb) ? `peak ${fmtMb(peakMb)}` : "peak —";
        }
      }

      // Median & P95 / Max
      let medMs = res ? res.median_ms : null;
      let p95Ms = res ? res.p95_ms : null;
      let maxMs = res ? res.max_ms : null;
      if (!res && live.latencies.length > 0) {
        const sorted = live.latencies.slice().sort((a, b) => a - b);
        medMs = percentile(sorted, 0.5);
        p95Ms = percentile(sorted, 0.95);
        maxMs = sorted[sorted.length - 1];
      }

      $(`${eng}-median`).textContent = fmtMs(medMs);
      const medSub = $(`${eng}-median-sub`);
      if (eng === "ha") {
        medSub.textContent = isNum(medMs) ? "reference baseline" : "baseline";
      } else {
        const r = fmtRatio(haMed, medMs);
        medSub.textContent = r ? `${r} faster median` : "—";
      }

      $(`${eng}-p95`).textContent = fmtMs(p95Ms);
      $(`${eng}-max-sub`).textContent = isNum(maxMs) ? `max ${fmtMs(maxMs)}` : "max —";

      // Footprint
      const binInfo = state.binarySizes[eng];
      const binLabel = binInfo && binInfo.label
        ? binInfo.label
        : (res && isNum(res.binary_bytes) ? fmtBytes(res.binary_bytes) : "—");
      $(`${eng}-footprint`).textContent = binLabel;

      // Diff / Error drawer
      const drawer = $(`${eng}-diff-drawer`);
      clearEl(drawer);
      if (res && (res.verdict === "DIFF" || res.verdict === "ERROR")) {
        const lines = Array.isArray(res.diff_summary) && res.diff_summary.length > 0
          ? res.diff_summary
          : [res.message || `${res.verdict} (${res.diff_count || 0} diffs)`];
        lines.slice(0, 8).forEach((ln) => {
          drawer.appendChild(el("div", { class: "diff-drawer-line", text: String(ln) }));
        });
        drawer.classList.remove("is-hidden");
      } else {
        drawer.classList.add("is-hidden");
      }
    });

    // Forth bare-metal hardware readout
    const forthRes = state.race.results.forth;
    const fStats = forthRes && forthRes.forth_stats ? forthRes.forth_stats : null;
    const fComp = sc && sc.forth_compile ? sc.forth_compile : null;

    const romTotal = fStats && isNum(fStats.rom_total_bytes)
      ? fStats.rom_total_bytes
      : (fComp && isNum(fComp.rom_total_bytes) ? fComp.rom_total_bytes : null);
    const romCode = fStats && isNum(fStats.rom_code_bytes)
      ? fStats.rom_code_bytes
      : (fComp && isNum(fComp.code_bytes) ? fComp.code_bytes : null);
    $("forth-rom-val").textContent = isNum(romTotal)
      ? `${romTotal} B${isNum(romCode) ? ` (${romCode} B code)` : ""}`
      : "—";

    const vmRam = fStats && isNum(fStats.bare_metal_ram_bytes) ? fStats.bare_metal_ram_bytes : null;
    $("forth-vmram-val").textContent = isNum(vmRam) ? fmtBytes(vmRam) : "< 4 KB";

    if (fStats && isNum(fStats.ops_executed)) {
      const depth = isNum(fStats.stack_high_water) ? ` · stk ${fStats.stack_high_water}` : "";
      $("forth-ops-val").textContent = `${fStats.ops_executed} ops${depth}`;
    } else {
      $("forth-ops-val").textContent = "—";
    }
  }

  function renderRomBreakdown(comp) {
    if (!comp) {
      ["rom-automations", "rom-triggers", "rom-strings", "rom-code-bytes", "rom-pool-bytes", "rom-total-bytes"].forEach((id) => {
        $(id).textContent = "—";
      });
      $("rom-seg-hdr").style.width = "0%";
      $("rom-seg-code").style.width = "0%";
      $("rom-seg-pool").style.width = "0%";
      return;
    }

    $("rom-automations").textContent = isNum(comp.automations) ? String(comp.automations) : "—";
    $("rom-triggers").textContent = isNum(comp.triggers) ? String(comp.triggers) : "—";
    $("rom-strings").textContent = isNum(comp.strings) ? String(comp.strings) : "—";
    $("rom-code-bytes").textContent = isNum(comp.code_bytes) ? `${comp.code_bytes} B` : "—";
    $("rom-pool-bytes").textContent = isNum(comp.string_pool_bytes) ? `${comp.string_pool_bytes} B` : "—";
    $("rom-total-bytes").textContent = isNum(comp.rom_total_bytes) ? `${comp.rom_total_bytes} B` : "—";

    const total = Math.max(1, comp.rom_total_bytes || 0);
    const codeB = Math.max(0, comp.code_bytes || 0);
    const poolB = Math.max(0, comp.string_pool_bytes || 0);
    const hdrB = Math.max(0, total - codeB - poolB);

    $("rom-seg-hdr").style.width = `${(hdrB / total) * 100}%`;
    $("rom-seg-code").style.width = `${(codeB / total) * 100}%`;
    $("rom-seg-pool").style.width = `${(poolB / total) * 100}%`;
  }

  function computeBarPct(bytes, maxBytes, minLogBytes, maxLogBytes, mode) {
    if (!isNum(bytes) || bytes <= 0) return 0;
    if (mode === "log") {
      const lo = Math.log10(Math.max(1, minLogBytes));
      const hi = Math.log10(Math.max(10, maxLogBytes));
      const cur = Math.log10(Math.max(1, bytes));
      return Math.max(2, Math.min(100, ((cur - lo) / (hi - lo)) * 100));
    }
    if (!isNum(maxBytes) || maxBytes <= 0) return 0;
    return Math.max(1.2, Math.min(100, (bytes / maxBytes) * 100));
  }

  function renderFootprintBars() {
    const mode = state.memScale;
    $("mem-scale-badge").textContent = mode.toUpperCase();
    $("mem-axis-hint").textContent = mode === "log" ? "Scale: log10 (bytes)" : "Scale: linear";

    const sc = getSelectedScenario();
    const haRes = state.race.results.ha;
    const margeRes = state.race.results.marge;
    const forthRes = state.race.results.forth;

    const haMb = haRes ? haRes.rss_mb : state.race.live.ha.rss_mb;
    const margeMb = margeRes ? margeRes.rss_mb : state.race.live.marge.rss_mb;
    const forthMb = forthRes ? forthRes.rss_mb : state.race.live.forth.rss_mb;
    const fStats = forthRes && forthRes.forth_stats ? forthRes.forth_stats : null;
    const bareBytes = fStats && isNum(fStats.bare_metal_ram_bytes) ? fStats.bare_metal_ram_bytes : null;

    const mbToBytes = (mb) => (isNum(mb) ? mb * 1024 * 1024 : null);
    const haBytes = mbToBytes(haMb);
    const margeBytes = mbToBytes(margeMb);
    const forthBytes = mbToBytes(forthMb);

    // Headline ratio
    const rssRatio = fmtRatio(haBytes, forthBytes);
    const binHaBytes = state.binarySizes.ha ? state.binarySizes.ha.bytes : null;
    const binForthBytes = state.binarySizes.forth ? state.binarySizes.forth.bytes : null;
    const binRatio = fmtRatio(binHaBytes, binForthBytes);

    const headlineParts = [];
    if (rssRatio) headlineParts.push(`Forth ${rssRatio} smaller RSS`);
    if (binRatio) headlineParts.push(`${binRatio} smaller binary`);
    $("mem-ratio-headline").textContent = headlineParts.length ? headlineParts.join(" · ") : "Awaiting run";
    $("bin-ratio-summary").textContent = binRatio ? `Forth ELF ${binRatio} smaller than HA venv` : "—";

    // Runtime RSS bars
    const rssContainer = $("rss-bars");
    clearEl(rssContainer);
    const maxRssBytes = Math.max(haBytes || 0, margeBytes || 0, forthBytes || 0, bareBytes || 0, 1);

    const rssRows = [
      { label: "Home Assistant", cls: "fp-fill-ha", bytes: haBytes, valText: fmtMb(haMb), ratio: haBytes ? "1×" : "" },
      { label: "Marge (Rust)", cls: "fp-fill-marge", bytes: margeBytes, valText: fmtMb(margeMb), ratio: fmtRatio(haBytes, margeBytes) ? `${fmtRatio(haBytes, margeBytes)}↓` : "" },
      { label: "Forth Linux RSS", cls: "fp-fill-forth", bytes: forthBytes, valText: fmtMb(forthMb), ratio: fmtRatio(haBytes, forthBytes) ? `${fmtRatio(haBytes, forthBytes)}↓` : "" },
      {
        label: "Forth Bare-Metal",
        cls: "fp-fill-bare",
        bytes: bareBytes,
        valText: isNum(bareBytes) ? fmtBytes(bareBytes) : "< 4 KB",
        ratio: fmtRatio(haBytes, bareBytes) ? `${fmtRatio(haBytes, bareBytes)}↓` : "SRAM",
      },
    ];

    rssRows.forEach((row) => {
      const pct = computeBarPct(row.bytes, maxRssBytes, 512, Math.max(maxRssBytes, 512 * 1024 * 1024), mode);
      rssContainer.appendChild(
        el("div", { class: "fp-row" }, [
          el("div", { class: "fp-label", text: row.label }),
          el("div", { class: "fp-track" }, [
            el("div", { class: `fp-fill ${row.cls}`, style: { width: `${pct.toFixed(2)}%` } }),
          ]),
          el("div", { class: "fp-val mono" }, [
            el("span", { text: row.valText }),
            row.ratio ? el("span", { class: "fp-ratio", text: row.ratio }) : null,
          ]),
        ])
      );
    });

    if (mode === "log") {
      rssContainer.appendChild(
        el("div", { class: "log-ticks mono" }, [
          el("span", { text: "1 KB" }),
          el("span", { text: "100 KB" }),
          el("span", { text: "10 MB" }),
          el("span", { text: "512 MB" }),
        ])
      );
    }

    // Binary / Artifact bars
    const binContainer = $("binary-bars");
    clearEl(binContainer);
    const margeBinBytes = (margeRes && isNum(margeRes.binary_bytes))
      ? margeRes.binary_bytes
      : (state.binarySizes.marge ? state.binarySizes.marge.bytes : null);
    const forthBinBytes = (forthRes && isNum(forthRes.binary_bytes))
      ? forthRes.binary_bytes
      : binForthBytes;
    const romBytes = (fStats && isNum(fStats.rom_total_bytes))
      ? fStats.rom_total_bytes
      : (sc && sc.forth_compile && isNum(sc.forth_compile.rom_total_bytes) ? sc.forth_compile.rom_total_bytes : null);

    const maxBinBytes = Math.max(binHaBytes || 0, margeBinBytes || 0, forthBinBytes || 0, romBytes || 0, 1);

    const binRows = [
      {
        label: "HA Python venv",
        cls: "fp-fill-ha",
        bytes: binHaBytes,
        valText: state.binarySizes.ha ? state.binarySizes.ha.label : fmtBytes(binHaBytes),
        ratio: "1×",
      },
      {
        label: "Marge Rust ELF",
        cls: "fp-fill-marge",
        bytes: margeBinBytes,
        valText: state.binarySizes.marge ? state.binarySizes.marge.label : fmtBytes(margeBinBytes),
        ratio: fmtRatio(binHaBytes, margeBinBytes) ? `${fmtRatio(binHaBytes, margeBinBytes)}↓` : "",
      },
      {
        label: "Forth C99 ELF",
        cls: "fp-fill-forth",
        bytes: forthBinBytes,
        valText: state.binarySizes.forth ? state.binarySizes.forth.label : fmtBytes(forthBinBytes),
        ratio: fmtRatio(binHaBytes, forthBinBytes) ? `${fmtRatio(binHaBytes, forthBinBytes)}↓` : "",
      },
      {
        label: "Forth ROM Image",
        cls: "fp-fill-bare",
        bytes: romBytes,
        valText: isNum(romBytes) ? `${romBytes} B ROM` : "—",
        ratio: fmtRatio(binHaBytes, romBytes) ? `${fmtRatio(binHaBytes, romBytes)}↓` : "",
      },
    ];

    binRows.forEach((row) => {
      const pct = computeBarPct(row.bytes, maxBinBytes, 100, Math.max(maxBinBytes, 512 * 1024 * 1024), mode);
      binContainer.appendChild(
        el("div", { class: "fp-row" }, [
          el("div", { class: "fp-label", text: row.label }),
          el("div", { class: "fp-track" }, [
            el("div", { class: `fp-fill ${row.cls}`, style: { width: `${pct.toFixed(2)}%` } }),
          ]),
          el("div", { class: "fp-val mono" }, [
            el("span", { text: row.valText }),
            row.ratio ? el("span", { class: "fp-ratio", text: row.ratio }) : null,
          ]),
        ])
      );
    });
  }

  // =========================================================================
  // Per-Step SVG Reaction Time Trace Chart
  // =========================================================================

  function renderLatencyChart() {
    const svg = $("latency-svg");
    const emptyEl = $("latency-empty");
    clearEl(svg);

    const steps = state.race.steps;
    const hasAnyPoint = steps.some((s) => isNum(s.ha_ms) || isNum(s.marge_ms) || isNum(s.forth_ms));
    if (!hasAnyPoint) {
      emptyEl.classList.remove("is-hidden");
      hideLatencyTooltip();
      return;
    }
    emptyEl.classList.add("is-hidden");

    const W = 640;
    const H = 260;
    const padL = 52;
    const padR = 16;
    const padT = 16;
    const padB = 28;
    const plotW = W - padL - padR;
    const plotH = H - padT - padB;

    const allVals = [];
    steps.forEach((s) => {
      if (isNum(s.ha_ms)) allVals.push(s.ha_ms);
      if (isNum(s.marge_ms)) allVals.push(s.marge_ms);
      if (isNum(s.forth_ms)) allVals.push(s.forth_ms);
    });

    const maxVal = Math.max(...allVals, 0.1);
    const positiveVals = allVals.filter((v) => v > 0);
    const minPosVal = positiveVals.length ? Math.min(...positiveVals) : 0.01;

    const isLog = state.latScale === "log";
    let yTicks = [];
    let yMap;

    if (isLog) {
      const minExp = Math.floor(Math.log10(Math.max(0.005, minPosVal)));
      const maxExp = Math.ceil(Math.log10(Math.max(1, maxVal)));
      const span = Math.max(1, maxExp - minExp);
      for (let e = minExp; e <= maxExp; e++) {
        yTicks.push(Math.pow(10, e));
      }
      yMap = (v) => {
        const clamped = Math.max(Math.pow(10, minExp), v);
        const norm = (Math.log10(clamped) - minExp) / span;
        return padT + plotH * (1 - Math.max(0, Math.min(1, norm)));
      };
    } else {
      const niceMax = niceCeil(maxVal);
      const tickCount = 4;
      for (let i = 0; i <= tickCount; i++) {
        yTicks.push((niceMax / tickCount) * i);
      }
      yMap = (v) => {
        const norm = Math.max(0, Math.min(1, v / niceMax));
        return padT + plotH * (1 - norm);
      };
    }

    const totalSlots = Math.max(steps.length, state.race.stepCount || steps.length, 1);
    const xMap = (idx) => {
      if (totalSlots === 1) return padL + plotW / 2;
      return padL + (idx / (totalSlots - 1)) * plotW;
    };

    // Horizontal gridlines & Y labels
    yTicks.forEach((tv) => {
      const y = yMap(tv);
      svg.appendChild(svgEl("line", {
        x1: padL,
        y1: y.toFixed(1),
        x2: W - padR,
        y2: y.toFixed(1),
        stroke: "#22272e",
        "stroke-width": 1,
      }));
      const lbl = tv === 0 ? "0" : (tv < 0.1 ? `${Math.round(tv * 1000)}µs` : (tv < 1 ? `${tv}ms` : `${Number(tv.toFixed(1))}ms`));
      svg.appendChild(svgEl("text", {
        x: padL - 7,
        y: (y + 3.5).toFixed(1),
        fill: "#6e7781",
        "font-family": "IBM Plex Mono, monospace",
        "font-size": 10,
        "text-anchor": "end",
        text: lbl,
      }));
    });

    // X-axis baseline & step ticks
    svg.appendChild(svgEl("line", {
      x1: padL,
      y1: padT + plotH,
      x2: W - padR,
      y2: padT + plotH,
      stroke: "#2d333b",
      "stroke-width": 1,
    }));

    const xTickInterval = Math.max(1, Math.ceil(totalSlots / 10));
    for (let i = 0; i < totalSlots; i++) {
      if (i === 0 || i === totalSlots - 1 || i % xTickInterval === 0) {
        const x = xMap(i);
        svg.appendChild(svgEl("text", {
          x: x.toFixed(1),
          y: H - 8,
          fill: "#6e7781",
          "font-family": "IBM Plex Mono, monospace",
          "font-size": 10,
          "text-anchor": "middle",
          text: `#${i + 1}`,
        }));
      }
    }

    // Series polylines & data nodes
    ENGINES.forEach((eng) => {
      const key = `${eng}_ms`;
      const color = ENGINE_META[eng].color;
      const pts = [];
      steps.forEach((s, idx) => {
        if (isNum(s[key])) {
          pts.push({ idx, x: xMap(idx), y: yMap(s[key]), val: s[key] });
        }
      });

      if (pts.length > 1) {
        const d = pts.map((p, i) => `${i === 0 ? "M" : "L"}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(" ");
        svg.appendChild(svgEl("path", {
          d,
          fill: "none",
          stroke: color,
          "stroke-width": 1.8,
          "stroke-linejoin": "round",
          "stroke-linecap": "round",
        }));
      }

      pts.forEach((p) => {
        svg.appendChild(svgEl("circle", {
          cx: p.x.toFixed(1),
          cy: p.y.toFixed(1),
          r: totalSlots > 40 ? 2 : 2.8,
          fill: color,
        }));
      });
    });

    // Hover crosshair group
    const hoverGroup = svgEl("g", { id: "svg-hover-group" });
    svg.appendChild(hoverGroup);

    if (isNum(state.hoveredStepIdx) && steps[state.hoveredStepIdx]) {
      drawChartHover(hoverGroup, steps[state.hoveredStepIdx], state.hoveredStepIdx, xMap, yMap, padT, plotH);
    }

    // Interactive capture overlay
    const overlay = svgEl("rect", {
      x: padL,
      y: padT,
      width: plotW,
      height: plotH,
      fill: "transparent",
      style: "cursor: crosshair;",
    });

    overlay.addEventListener("mousemove", (ev) => {
      const rect = svg.getBoundingClientRect();
      if (rect.width <= 0) return;
      const relX = ((ev.clientX - rect.left) / rect.width) * W;
      const norm = totalSlots === 1 ? 0 : (relX - padL) / plotW;
      const nearest = Math.max(0, Math.min(steps.length - 1, Math.round(norm * (totalSlots - 1))));
      if (steps[nearest]) {
        state.hoveredStepIdx = nearest;
        drawChartHover(hoverGroup, steps[nearest], nearest, xMap, yMap, padT, plotH);
        showLatencyTooltip(steps[nearest], nearest, xMap(nearest) / W);
        highlightStepRow(nearest);
      }
    });

    overlay.addEventListener("mouseleave", () => {
      state.hoveredStepIdx = null;
      clearEl(hoverGroup);
      hideLatencyTooltip();
      highlightStepRow(null);
    });

    svg.appendChild(overlay);
  }

  function drawChartHover(group, step, idx, xMap, yMap, padT, plotH) {
    clearEl(group);
    const x = xMap(idx);
    group.appendChild(svgEl("line", {
      x1: x.toFixed(1),
      y1: padT,
      x2: x.toFixed(1),
      y2: padT + plotH,
      stroke: "#4b5563",
      "stroke-width": 1,
      "stroke-dasharray": "3 3",
    }));

    ENGINES.forEach((eng) => {
      const v = step[`${eng}_ms`];
      if (!isNum(v)) return;
      const y = yMap(v);
      group.appendChild(svgEl("circle", {
        cx: x.toFixed(1),
        cy: y.toFixed(1),
        r: 5,
        fill: "#111315",
        stroke: ENGINE_META[eng].color,
        "stroke-width": 2,
      }));
    });
  }

  function showLatencyTooltip(step, idx, normX) {
    const tt = $("latency-tooltip");
    clearEl(tt);

    tt.appendChild(el("div", { class: "tt-head" }, [
      el("span", { class: "tt-id", text: `#${idx + 1} ${step.step_id}` }),
      el("span", { class: `ch-badge ch-badge-${String(step.kind || "mqtt").toLowerCase()}`, text: step.kind || "mqtt" }),
    ]));

    ENGINES.forEach((eng) => {
      tt.appendChild(el("div", { class: "tt-row" }, [
        el("span", { class: "tt-label" }, [
          el("span", { class: "tt-swatch", style: { backgroundColor: ENGINE_META[eng].color } }),
          ENGINE_META[eng].short,
        ]),
        el("strong", { text: fmtMs(step[`${eng}_ms`]) }),
      ]));
    });

    const fRatio = fmtRatio(step.ha_ms, step.forth_ms);
    const mRatio = fmtRatio(step.ha_ms, step.marge_ms);
    if (fRatio || mRatio) {
      tt.appendChild(el("div", { class: "tt-ratio" }, [
        el("span", { text: mRatio ? `Marge ${mRatio}` : "" }),
        el("span", { text: fRatio ? `Forth ${fRatio} vs HA` : "" }),
      ]));
    }

    tt.classList.remove("is-hidden");
    const wrap = $("latency-chart-wrap");
    const wrapW = wrap.clientWidth || 500;
    const tipW = tt.offsetWidth || 205;
    const anchorX = normX * wrapW;
    const leftPx = anchorX + 14 + tipW > wrapW
      ? Math.max(8, anchorX - tipW - 14)
      : Math.min(wrapW - tipW - 8, anchorX + 14);
    tt.style.left = `${leftPx}px`;
    tt.style.top = "10px";
  }

  function hideLatencyTooltip() {
    $("latency-tooltip").classList.add("is-hidden");
  }

  function niceCeil(val) {
    if (val <= 0) return 1;
    const exp = Math.floor(Math.log10(val));
    const base = Math.pow(10, exp);
    const frac = val / base;
    let nice;
    if (frac <= 1) nice = 1;
    else if (frac <= 2) nice = 2;
    else if (frac <= 5) nice = 5;
    else nice = 10;
    return nice * base;
  }

  // =========================================================================
  // Step-by-Step Timing Table
  // =========================================================================

  function renderStepTable() {
    const tbody = $("step-trace-tbody");
    clearEl(tbody);
    const steps = state.race.steps;
    const total = state.race.stepCount || steps.length;
    $("steps-count-meta").textContent = `${steps.length} / ${total || "—"} steps`;

    const haTot = state.race.results.ha ? state.race.results.ha.total_ms : null;
    const forthTot = state.race.results.forth ? state.race.results.forth.total_ms : null;
    const totRatio = fmtRatio(haTot, forthTot);
    $("steps-total-meta").textContent = totRatio ? `Total run: Forth ${totRatio} faster` : "—";

    if (steps.length === 0) {
      tbody.appendChild(el("tr", { class: "empty-row" }, [
        el("td", { colspan: 7, text: "No trace recorded yet. Run a 3-Way Race to stream live step timings." }),
      ]));
      return;
    }

    const frag = document.createDocumentFragment();
    steps.forEach((step, idx) => {
      const ratio = fmtRatio(step.ha_ms, step.forth_ms);
      const kindCls = `ch-badge ch-badge-${String(step.kind || "mqtt").toLowerCase()}`;
      const tr = el("tr", {
        dataset: { stepIdx: idx },
        class: state.hoveredStepIdx === idx ? "is-highlighted" : "",
        onmouseenter: () => {
          state.hoveredStepIdx = idx;
          renderLatencyChart();
          highlightStepRow(idx);
        },
        onmouseleave: () => {
          state.hoveredStepIdx = null;
          renderLatencyChart();
          hideLatencyTooltip();
          highlightStepRow(null);
        },
      }, [
        el("td", { class: "col-num", text: idx + 1 }),
        el("td", { class: "col-id", title: step.step_id, text: step.step_id }),
        el("td", { class: "col-ch" }, [el("span", { class: kindCls, text: step.kind || "mqtt" })]),
        el("td", { class: "col-ms", text: fmtMs(step.ha_ms) }),
        el("td", { class: "col-ms", text: fmtMs(step.marge_ms) }),
        el("td", { class: "col-ms", text: fmtMs(step.forth_ms) }),
        el("td", { class: "col-ratio", text: ratio || "—" }),
      ]);
      frag.appendChild(tr);
    });
    tbody.appendChild(frag);
  }

  function highlightStepRow(idx) {
    const rows = $("step-trace-tbody").querySelectorAll("tr[data-step-idx]");
    rows.forEach((tr) => {
      tr.classList.toggle("is-highlighted", idx !== null && Number(tr.dataset.stepIdx) === idx);
    });
  }

  // =========================================================================
  // MODE 2: LIVE 3-ENGINE HOUSE SANDBOX
  // =========================================================================

  async function fetchSandboxState() {
    try {
      const resp = await fetch("/api/sandbox/state");
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();
      applySandboxState(data);
    } catch (err) {
      // Quietly handle if sandbox not yet started or unreachable
      if (state.mode === "sandbox") {
        showBanner(`Sandbox status check failed: ${err.message}`);
      }
    }
  }

  function applySandboxState(data) {
    if (!data) return;
    if (data.status) state.sandbox.status = data.status;
    if (data.engines) {
      ENGINES.forEach((eng) => {
        if (data.engines[eng]) {
          state.sandbox.engines[eng] = data.engines[eng];
        }
      });
    }
    if (typeof data.yaml === "string" && data.yaml.length > 0) {
      state.sandbox.yaml = data.yaml;
      renderYamlCode($("sandbox-code-yaml"), data.yaml);
    }
    if (typeof data.forth_listing === "string" && data.forth_listing.length > 0) {
      state.sandbox.forth_listing = data.forth_listing;
      renderForthCode($("sandbox-code-forth"), data.forth_listing);
    }
    if (data.forth_compile) {
      state.sandbox.forth_compile = data.forth_compile;
      renderSandboxRom(data.forth_compile);
    }
    if (Array.isArray(data.log) && data.log.length > 0 && state.sandbox.log.length === 0) {
      state.sandbox.log = data.log.map(normalizeLogEntry);
    }
    updateGlobalActivityDot();
    renderSandboxView();
  }

  function normalizeLogEntry(entry) {
    const res = entry.results || entry;
    const haMs = res.ha && isNum(res.ha.latency_ms) ? res.ha.latency_ms : (isNum(entry.ha_ms) ? entry.ha_ms : null);
    const margeMs = res.marge && isNum(res.marge.latency_ms) ? res.marge.latency_ms : (isNum(entry.marge_ms) ? entry.marge_ms : null);
    const forthMs = res.forth && isNum(res.forth.latency_ms) ? res.forth.latency_ms : (isNum(entry.forth_ms) ? entry.forth_ms : null);
    return {
      time: entry.time || entry.ts || fmtTimeNow(),
      action: entry.label || entry.action || "event",
      ha_ms: haMs,
      marge_ms: margeMs,
      forth_ms: forthMs,
      synced: typeof entry.synced === "boolean" ? entry.synced : true,
    };
  }

  function startBootStopwatch(label) {
    stopBootStopwatch();
    state.sandbox.bootStartedAt = performance.now();
    state.sandbox.status = "starting";
    state.sandbox.busy = true;
    ENGINES.forEach((eng) => {
      state.sandbox.engines[eng] = {
        ...(state.sandbox.engines[eng] || {}),
        status: "booting",
      };
    });
    updateGlobalActivityDot();
    renderSandboxView();

    const tick = () => {
      const elapsed = (performance.now() - state.sandbox.bootStartedAt) / 1000;
      $("sandbox-status-detail").textContent = `${label} (${elapsed.toFixed(1)}s — waiting for Python HA…)`;
    };
    tick();
    state.sandbox.bootTimerId = setInterval(tick, 100);
  }

  function stopBootStopwatch() {
    if (state.sandbox.bootTimerId !== null) {
      clearInterval(state.sandbox.bootTimerId);
      state.sandbox.bootTimerId = null;
    }
    state.sandbox.busy = false;
  }

  async function sandboxStart() {
    if (state.sandbox.busy) return;
    hideBanner();
    startBootStopwatch("Booting Home Assistant, Marge, and Marge-Forth simultaneously");
    try {
      const resp = await fetch("/api/sandbox/start", { method: "POST" });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();
      stopBootStopwatch();
      applySandboxState(data);

      // Log initial cold boot times
      const e = state.sandbox.engines;
      prependSandboxLog({
        time: fmtTimeNow(),
        action: "BOOT ALL 3",
        ha_ms: e.ha ? e.ha.boot_ms : null,
        marge_ms: e.marge ? e.marge.boot_ms : null,
        forth_ms: e.forth ? e.forth.boot_ms : null,
        synced: checkSandboxSync().allMatch,
      });
      renderSandboxLog();
    } catch (err) {
      stopBootStopwatch();
      state.sandbox.status = "error";
      showBanner(`Failed to boot live engines: ${err.message}`);
      updateGlobalActivityDot();
      renderSandboxView();
    }
  }

  async function sandboxReboot() {
    if (state.sandbox.busy) return;
    hideBanner();
    startBootStopwatch("Cold rebooting all 3 engines simultaneously");
    try {
      const resp = await fetch("/api/sandbox/reboot", { method: "POST" });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();
      stopBootStopwatch();

      const res = data.results || {};
      state.sandbox.status = "running";
      ENGINES.forEach((eng) => {
        if (res[eng]) {
          state.sandbox.engines[eng] = {
            ...(state.sandbox.engines[eng] || {}),
            ...res[eng],
            status: "running",
          };
        }
      });

      prependSandboxLog({
        time: fmtTimeNow(),
        action: "COLD REBOOT",
        ha_ms: res.ha ? res.ha.boot_ms : null,
        marge_ms: res.marge ? res.marge.boot_ms : null,
        forth_ms: res.forth ? res.forth.boot_ms : null,
        synced: checkSandboxSync().allMatch,
      });

      updateGlobalActivityDot();
      renderSandboxView();
    } catch (err) {
      stopBootStopwatch();
      state.sandbox.status = "error";
      showBanner(`Cold reboot failed: ${err.message}`);
      updateGlobalActivityDot();
      renderSandboxView();
    }
  }

  async function sandboxStop() {
    if (state.sandbox.busy) return;
    hideBanner();
    state.sandbox.busy = true;
    updateGlobalActivityDot();
    try {
      const resp = await fetch("/api/sandbox/stop", { method: "POST" });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      state.sandbox.status = "stopped";
      ENGINES.forEach((eng) => {
        if (state.sandbox.engines[eng]) {
          state.sandbox.engines[eng].status = "stopped";
        }
      });
    } catch (err) {
      showBanner(`Stop failed: ${err.message}`);
    } finally {
      state.sandbox.busy = false;
      updateGlobalActivityDot();
      renderSandboxView();
    }
  }

  async function sendSandboxAction(action, value = undefined) {
    if (state.sandbox.status !== "running") return;
    hideBanner();
    const payload = value !== undefined ? { action, value } : { action };
    try {
      const resp = await fetch("/api/sandbox/action", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();
      const res = data.results || {};

      ENGINES.forEach((eng) => {
        if (res[eng]) {
          const prev = state.sandbox.engines[eng] || {};
          state.sandbox.engines[eng] = {
            ...prev,
            status: "running",
            last_latency_ms: isNum(res[eng].latency_ms) ? res[eng].latency_ms : prev.last_latency_ms,
            rss_mb: isNum(res[eng].rss_mb) ? res[eng].rss_mb : prev.rss_mb,
            states: res[eng].states ? res[eng].states : prev.states,
            forth_stats: res[eng].forth_stats ? res[eng].forth_stats : prev.forth_stats,
          };
        }
      });

      const syncInfo = checkSandboxSync();
      const label = action === "temp" ? `temp -> ${Number(value).toFixed(1)}°C` : action;
      prependSandboxLog({
        time: fmtTimeNow(),
        action: label,
        ha_ms: res.ha ? res.ha.latency_ms : null,
        marge_ms: res.marge ? res.marge.latency_ms : null,
        forth_ms: res.forth ? res.forth.latency_ms : null,
        synced: syncInfo.allMatch,
      });

      renderSandboxView();
    } catch (err) {
      showBanner(`Action '${action}' failed: ${err.message}`);
    }
  }

  async function dispatchTempUpdate(val) {
    state.sandbox.tempPending = val;
    if (state.sandbox.tempInFlight) return;
    state.sandbox.tempInFlight = true;
    try {
      while (state.sandbox.tempPending !== null) {
        const nextVal = state.sandbox.tempPending;
        state.sandbox.tempPending = null;
        await sendSandboxAction("temp", nextVal);
      }
    } finally {
      state.sandbox.tempInFlight = false;
    }
  }

  async function sandboxBurst(count = 100) {
    if (state.sandbox.status !== "running" || state.sandbox.busy) return;
    hideBanner();
    state.sandbox.busy = true;
    const btn = $("btn-sandbox-burst");
    const origText = btn.textContent;
    btn.textContent = `Running ${count}-msg burst…`;
    btn.disabled = true;
    updateGlobalActivityDot();

    try {
      const resp = await fetch("/api/sandbox/burst", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ count }),
      });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();
      state.sandbox.lastBurst = data;

      const res = data.results || {};
      ENGINES.forEach((eng) => {
        if (res[eng] && state.sandbox.engines[eng]) {
          if (isNum(res[eng].peak_rss_mb)) state.sandbox.engines[eng].rss_mb = res[eng].peak_rss_mb;
          if (isNum(res[eng].median_ms)) state.sandbox.engines[eng].last_latency_ms = res[eng].median_ms;
          if (res[eng].forth_stats) state.sandbox.engines[eng].forth_stats = res[eng].forth_stats;
          if (res[eng].states) state.sandbox.engines[eng].states = res[eng].states;
        }
      });

      prependSandboxLog({
        time: fmtTimeNow(),
        action: `BURST ×${data.count || count} (median)`,
        ha_ms: res.ha ? res.ha.median_ms : null,
        marge_ms: res.marge ? res.marge.median_ms : null,
        forth_ms: res.forth ? res.forth.median_ms : null,
        synced: checkSandboxSync().allMatch,
      });

      renderSandboxView();
    } catch (err) {
      showBanner(`Burst benchmark failed: ${err.message}`);
    } finally {
      state.sandbox.busy = false;
      btn.textContent = origText;
      updateGlobalActivityDot();
      renderSandboxView();
    }
  }

  function prependSandboxLog(entry) {
    state.sandbox.log.unshift(entry);
    if (state.sandbox.log.length > 120) {
      state.sandbox.log.length = 120;
    }
  }

  // =========================================================================
  // MODE 2: Sandbox Renderers
  // =========================================================================

  function checkSandboxSync() {
    const runningEngines = ENGINES.filter((e) => state.sandbox.engines[e] && state.sandbox.engines[e].states);
    const divergedKeys = new Set();
    if (runningEngines.length < 2) {
      return { allMatch: true, divergedKeys, activeCount: runningEngines.length };
    }
    const allKeys = new Set(DEFAULT_ENTITY_ORDER);
    runningEngines.forEach((e) => {
      Object.keys(state.sandbox.engines[e].states || {}).forEach((k) => allKeys.add(k));
    });

    allKeys.forEach((k) => {
      const vals = runningEngines.map((e) => {
        const v = state.sandbox.engines[e].states[k];
        return v === undefined || v === null ? "" : String(v);
      });
      if (new Set(vals).size > 1) {
        divergedKeys.add(k);
      }
    });

    return {
      allMatch: divergedKeys.size === 0,
      divergedKeys,
      activeCount: runningEngines.length,
    };
  }

  function renderSandboxRom(comp) {
    if (!comp) return;
    $("sb-rom-automations").textContent = isNum(comp.automations) ? String(comp.automations) : "—";
    $("sb-rom-triggers").textContent = isNum(comp.triggers) ? String(comp.triggers) : "—";
    $("sb-rom-code").textContent = isNum(comp.code_bytes) ? `${comp.code_bytes} B` : "—";
    $("sb-rom-pool").textContent = isNum(comp.string_pool_bytes) ? `${comp.string_pool_bytes} B` : "—";
    $("sb-rom-total").textContent = isNum(comp.rom_total_bytes) ? `${comp.rom_total_bytes} B` : "—";
  }

  function renderSandboxView() {
    const st = state.sandbox.status;
    const isRunning = st === "running";
    const isStarting = st === "starting";
    const busy = state.sandbox.busy;

    // Global sandbox status tag & detail
    const tag = $("sandbox-global-status");
    const detail = $("sandbox-status-detail");
    if (isStarting) {
      setStatusTag(tag, "BOOTING", "booting");
    } else if (isRunning) {
      setStatusTag(tag, "3 ENGINES LIVE", "live");
      const haBoot = state.sandbox.engines.ha ? state.sandbox.engines.ha.boot_ms : null;
      const fBoot = state.sandbox.engines.forth ? state.sandbox.engines.forth.boot_ms : null;
      const r = fmtRatio(haBoot, fBoot);
      detail.textContent = r
        ? `Live MQTT fan-out active · Forth booted ${r} faster than Home Assistant`
        : "Live MQTT fan-out active across all 3 real engine processes.";
    } else if (st === "error") {
      setStatusTag(tag, "ERROR", "error");
      detail.textContent = "One or more engines reported an error.";
    } else {
      setStatusTag(tag, "STOPPED", "idle");
      detail.textContent = "All 3 processes offline. Boot to attach live MQTT fan-out.";
    }

    // Top control buttons
    $("btn-sandbox-start").disabled = isRunning || isStarting || busy;
    $("btn-sandbox-burst").disabled = !isRunning || busy;
    $("btn-sandbox-reboot").disabled = !isRunning || busy;
    $("btn-sandbox-stop").disabled = (!isRunning && st !== "error") || busy;

    // Interactive smart-home controls enabled state
    const interactiveDisabled = !isRunning || busy;
    document.querySelectorAll("#house-controls-grid .ctrl-btn, #house-controls-grid .preset-btn").forEach((b) => {
      b.disabled = interactiveDisabled;
    });
    $("act-temp-slider").disabled = interactiveDisabled;

    // Sync active toggle visual state from Marge / HA states
    const refStates = (state.sandbox.engines.ha && state.sandbox.engines.ha.states)
      || (state.sandbox.engines.marge && state.sandbox.engines.marge.states)
      || {};

    const motionState = String(refStates["binary_sensor.hall_motion"] || "").toLowerCase();
    $("act-motion-on").classList.toggle("is-on", motionState === "on");
    $("act-motion-off").classList.toggle("is-on", motionState === "off");

    const doorState = String(refStates["binary_sensor.front_door"] || "").toLowerCase();
    $("act-door-open").classList.toggle("is-on", doorState === "on");
    $("act-door-close").classList.toggle("is-on", doorState === "off");

    const lampState = String(refStates["switch.hall_lamp"] || "").toLowerCase();
    $("act-lamp-on").classList.toggle("is-on", lampState === "on");
    $("act-lamp-off").classList.toggle("is-on", lampState === "off");

    const fanState = String(refStates["switch.porch_fan"] || "").toLowerCase();
    $("act-fan-on").classList.toggle("is-on", fanState === "on");
    $("act-fan-off").classList.toggle("is-on", fanState === "off");

    if (refStates["sensor.porch_temp"] !== undefined && !state.sandbox.tempInFlight) {
      const parsed = parseFloat(refStates["sensor.porch_temp"]);
      if (Number.isFinite(parsed)) {
        updateTempSliderDisplay(parsed, true);
      }
    }

    // Cross-engine consensus check
    const syncInfo = checkSandboxSync();
    const syncBadge = $("sandbox-sync-badge");
    syncBadge.classList.remove("is-synced", "is-diverged");
    if (!isRunning) {
      syncBadge.textContent = isStarting ? "BOOTING" : "OFFLINE";
    } else if (syncInfo.allMatch) {
      syncBadge.textContent = `${syncInfo.activeCount}/3 IN SYNC`;
      syncBadge.classList.add("is-synced");
    } else {
      syncBadge.textContent = `DIVERGENCE (${syncInfo.divergedKeys.size})`;
      syncBadge.classList.add("is-diverged");
    }

    // 3 Live Engine Cards
    renderSandboxEngineCards(syncInfo.divergedKeys);
    renderBurstPanel();
    renderSandboxLog();
  }

  function updateTempSliderDisplay(val, syncInput = false) {
    const num = Number(val);
    const label = $("temp-slider-val");
    label.textContent = `${num.toFixed(1)}°C`;
    label.classList.toggle("is-overheat", num > 28.0);
    if (syncInput) {
      $("act-temp-slider").value = String(num);
    }
  }

  function renderSandboxEngineCards(divergedKeys) {
    const haEng = state.sandbox.engines.ha || {};
    const haLat = haEng.last_latency_ms;
    const haBoot = haEng.boot_ms;

    ENGINES.forEach((eng) => {
      const info = state.sandbox.engines[eng] || {};
      const st = info.status || (state.sandbox.status === "starting" ? "booting" : "stopped");
      const statusEl = $(`sb-${eng}-status`);
      if (st === "running") setStatusTag(statusEl, "RUNNING", "live");
      else if (st === "booting") setStatusTag(statusEl, "BOOTING", "booting");
      else if (st === "error") setStatusTag(statusEl, "ERROR", "error");
      else setStatusTag(statusEl, "STOPPED", "idle");

      const isLive = st === "running";
      const latMs = isLive && isNum(info.last_latency_ms) && info.last_latency_ms > 0 ? info.last_latency_ms : null;
      const rssMb = isLive && isNum(info.rss_mb) && info.rss_mb > 0 ? info.rss_mb : null;
      const bootMs = isLive && isNum(info.boot_ms) && info.boot_ms > 0 ? info.boot_ms : null;
      const haLatVal = isLive && isNum(haLat) && haLat > 0 ? haLat : null;
      const haBootVal = isLive && isNum(haBoot) && haBoot > 0 ? haBoot : null;

      $(`sb-${eng}-latency`).textContent = fmtMs(latMs);
      const latSub = $(`sb-${eng}-lat-sub`);
      if (eng === "ha") {
        latSub.textContent = isNum(latMs) ? "reference baseline" : "baseline";
      } else {
        const r = fmtRatio(haLatVal, latMs);
        latSub.textContent = r ? `${r} faster vs HA` : "—";
      }

      $(`sb-${eng}-rss`).textContent = fmtMb(rssMb);
      const bootEl = $(`sb-${eng}-boot`);
      if (isNum(bootMs)) {
        const bRatio = eng !== "ha" ? fmtRatio(haBootVal, bootMs) : null;
        bootEl.textContent = bRatio ? `boot ${fmtBoot(bootMs)} (${bRatio})` : `boot ${fmtBoot(bootMs)}`;
      } else {
        bootEl.textContent = "boot —";
      }

      // Entity rows
      const listEl = $(`sb-${eng}-entities`);
      clearEl(listEl);
      const statesMap = info.states || {};
      const keys = [...DEFAULT_ENTITY_ORDER];
      Object.keys(statesMap).forEach((k) => {
        if (!keys.includes(k)) keys.push(k);
      });

      keys.forEach((entityId) => {
        const rawVal = statesMap[entityId];
        const hasVal = rawVal !== undefined && rawVal !== null && rawVal !== "";
        const strVal = hasVal ? String(rawVal) : "—";
        const lower = strVal.toLowerCase();

        let dotCls = "entity-dot";
        let valCls = "entity-val";
        let displayVal = strVal;

        if (entityId.startsWith("sensor.porch_temp") && hasVal) {
          const t = parseFloat(strVal);
          displayVal = Number.isFinite(t) ? `${t.toFixed(1)}°C` : strVal;
          valCls += Number.isFinite(t) && t > 28.0 ? " val-hot" : " val-num";
          if (Number.isFinite(t) && t > 28.0) dotCls += " state-hot";
        } else if (entityId.startsWith("automation.") && lower === "on") {
          dotCls += " state-auto";
          valCls += " val-on";
        } else if (lower === "on") {
          dotCls += " state-on";
          valCls += " val-on";
        } else if (lower === "off") {
          valCls += " val-off";
        }

        const isDiv = state.sandbox.status === "running" && divergedKeys.has(entityId);
        listEl.appendChild(el("div", { class: `entity-row${isDiv ? " is-diverged" : ""}` }, [
          el("div", { class: "entity-name-wrap" }, [
            el("span", { class: dotCls }),
            el("span", { class: "entity-id", title: entityId, text: entityId }),
          ]),
          el("span", { class: valCls, text: displayVal }),
        ]));
      });
    });

    // Forth live VM internals strip
    const forthInfo = state.sandbox.engines.forth || {};
    const fs = forthInfo.forth_stats || {};
    const comp = state.sandbox.forth_compile || {};
    $("sb-forth-ops").textContent = isNum(fs.ops_executed) ? String(fs.ops_executed) : "—";
    $("sb-forth-stack").textContent = isNum(fs.stack_high_water) ? String(fs.stack_high_water) : "—";
    const codeB = isNum(fs.rom_code_bytes) ? fs.rom_code_bytes : (isNum(comp.code_bytes) ? comp.code_bytes : null);
    $("sb-forth-code").textContent = isNum(codeB) ? `${codeB} B` : "—";
    $("sb-forth-ram").textContent = isNum(fs.bare_metal_ram_bytes) ? fmtBytes(fs.bare_metal_ram_bytes) : "—";
  }

  function renderBurstPanel() {
    const data = state.sandbox.lastBurst;
    const emptyEl = $("burst-empty");
    const gridEl = $("burst-grid");

    if (!data || !data.results) {
      emptyEl.classList.remove("is-hidden");
      gridEl.classList.add("is-hidden");
      $("burst-meta").textContent = "Not run yet";
      $("burst-speedup").textContent = "—";
      return;
    }

    emptyEl.classList.add("is-hidden");
    gridEl.classList.remove("is-hidden");
    clearEl(gridEl);

    const res = data.results;
    const count = data.count || 100;
    $("burst-meta").textContent = `${count} MQTT sensor updates`;

    const haTp = res.ha && isNum(res.ha.throughput) ? res.ha.throughput : null;
    const forthTp = res.forth && isNum(res.forth.throughput) ? res.forth.throughput : null;
    const tpRatio = fmtRatio(forthTp, haTp);
    $("burst-speedup").textContent = tpRatio ? `Forth ${tpRatio} throughput vs HA` : "—";

    const maxTp = Math.max(
      ...ENGINES.map((e) => (res[e] && isNum(res[e].throughput) ? res[e].throughput : 0)),
      1
    );

    ENGINES.forEach((eng) => {
      const r = res[eng] || {};
      const tp = isNum(r.throughput) ? r.throughput : 0;
      const pct = Math.max(2, Math.min(100, (tp / maxTp) * 100));
      const ratio = eng !== "ha" ? fmtRatio(tp, haTp) : null;

      gridEl.appendChild(el("div", { class: "burst-row mono" }, [
        el("div", { class: "burst-row-top" }, [
          el("span", { class: `burst-eng-name ch-text-${eng}`, text: ENGINE_META[eng].name }),
          el("span", { class: "burst-throughput", text: isNum(r.throughput) ? `${Math.round(r.throughput).toLocaleString("en-US")} msg/s` : "—" }),
        ]),
        el("div", { class: "burst-bar-track" }, [
          el("div", { class: `burst-bar-fill fill-${eng}`, style: { width: `${pct.toFixed(1)}%` } }),
        ]),
        el("div", { class: "burst-row-stats" }, [
          el("span", { text: `total ${fmtBoot(r.total_ms)}` }),
          el("span", { text: `med ${fmtMs(r.median_ms)}` }),
          el("span", { text: `p95 ${fmtMs(r.p95_ms)}` }),
          el("span", { text: `peak ${fmtMb(r.peak_rss_mb)}` }),
          ratio ? el("span", { class: eng === "forth" ? "delta-cyan" : "delta-good", text: `${ratio} vs HA` }) : null,
        ]),
      ]));
    });
  }

  function renderSandboxLog() {
    const tbody = $("sandbox-log-tbody");
    clearEl(tbody);
    const entries = state.sandbox.log;
    $("sandbox-log-count").textContent = `${entries.length} event${entries.length === 1 ? "" : "s"}`;

    if (entries.length === 0) {
      tbody.appendChild(el("tr", { class: "empty-row" }, [
        el("td", { colspan: 7, text: "No live actions recorded yet." }),
      ]));
      return;
    }

    const frag = document.createDocumentFragment();
    entries.forEach((item) => {
      const ratio = fmtRatio(item.ha_ms, item.forth_ms);
      frag.appendChild(el("tr", {}, [
        el("td", { class: "col-num", text: item.time }),
        el("td", { text: item.action }),
        el("td", { class: "col-ms", text: fmtMs(item.ha_ms) }),
        el("td", { class: "col-ms", text: fmtMs(item.marge_ms) }),
        el("td", { class: "col-ms", text: fmtMs(item.forth_ms) }),
        el("td", { class: "col-ratio", text: ratio || "—" }),
        el("td", { class: "col-sync" }, [
          el("span", {
            class: `status-tag ${item.synced ? "status-match" : "status-diff"} mono`,
            text: item.synced ? "OK" : "DIFF",
          }),
        ]),
      ]));
    });
    tbody.appendChild(frag);
  }

  // =========================================================================
  // Event Binding & Initialization
  // =========================================================================

  function bindEvents() {
    // Banner dismiss
    $("bench-banner-close").addEventListener("click", hideBanner);

    // Mode tabs
    $("tab-race").addEventListener("click", () => switchMode("race"));
    $("tab-sandbox").addEventListener("click", () => switchMode("sandbox"));

    // Scenario selector & race button
    $("scenario-select").addEventListener("change", (ev) => {
      selectScenario(ev.target.value);
    });
    $("btn-run-race").addEventListener("click", toggleRace);

    // Memory scale toggle
    [$("scale-linear"), $("scale-log")].forEach((btn) => {
      btn.addEventListener("click", () => {
        state.memScale = btn.dataset.scale;
        $("scale-linear").classList.toggle("is-active", state.memScale === "linear");
        $("scale-log").classList.toggle("is-active", state.memScale === "log");
        renderFootprintBars();
      });
    });

    // Latency scale toggle
    [$("lat-scale-linear"), $("lat-scale-log")].forEach((btn) => {
      btn.addEventListener("click", () => {
        state.latScale = btn.dataset.latScale;
        $("lat-scale-linear").classList.toggle("is-active", state.latScale === "linear");
        $("lat-scale-log").classList.toggle("is-active", state.latScale === "log");
        renderLatencyChart();
      });
    });

    // Inspector tabs
    [$("insp-tab-split"), $("insp-tab-yaml"), $("insp-tab-forth")].forEach((btn) => {
      btn.addEventListener("click", () => {
        state.inspectorView = btn.dataset.insp;
        const panes = $("inspector-panes");
        panes.classList.remove("view-split", "view-yaml", "view-forth");
        panes.classList.add(`view-${state.inspectorView}`);
        [$("insp-tab-split"), $("insp-tab-yaml"), $("insp-tab-forth")].forEach((b) => {
          b.classList.toggle("is-active", b.dataset.insp === state.inspectorView);
        });
      });
    });

    // Sandbox lifecycle controls
    $("btn-sandbox-start").addEventListener("click", sandboxStart);
    $("btn-sandbox-burst").addEventListener("click", () => sandboxBurst(100));
    $("btn-sandbox-reboot").addEventListener("click", sandboxReboot);
    $("btn-sandbox-stop").addEventListener("click", sandboxStop);

    // House rules inspector drawer toggle
    $("btn-toggle-house-rules").addEventListener("click", () => {
      state.sandbox.rulesOpen = !state.sandbox.rulesOpen;
      $("house-rules-drawer").classList.toggle("is-hidden", !state.sandbox.rulesOpen);
      $("btn-toggle-house-rules").setAttribute("aria-expanded", String(state.sandbox.rulesOpen));
      $("btn-toggle-house-rules").textContent = state.sandbox.rulesOpen ? "Hide House Rules" : "Inspect House Rules";
    });

    // Sandbox interactive action buttons
    document.querySelectorAll("#house-controls-grid .ctrl-btn[data-action]").forEach((btn) => {
      btn.addEventListener("click", () => {
        sendSandboxAction(btn.dataset.action);
      });
    });

    // Temperature slider & quick presets
    const slider = $("act-temp-slider");
    slider.addEventListener("input", () => {
      updateTempSliderDisplay(slider.value, false);
    });
    slider.addEventListener("change", () => {
      const val = parseFloat(slider.value);
      updateTempSliderDisplay(val, false);
      dispatchTempUpdate(val);
    });

    document.querySelectorAll("#house-controls-grid .preset-btn[data-temp]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const val = parseFloat(btn.dataset.temp);
        updateTempSliderDisplay(val, true);
        dispatchTempUpdate(val);
      });
    });

    // Clear sandbox log
    $("btn-clear-log").addEventListener("click", () => {
      state.sandbox.log = [];
      renderSandboxLog();
    });
  }

  function init() {
    bindEvents();
    renderSandboxView();
    loadScenarios();
    // Quietly probe sandbox state so header dot reflects already-running engines
    fetchSandboxState();
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
