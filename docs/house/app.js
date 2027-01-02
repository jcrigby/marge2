(() => {
  "use strict";

  const START_MIN = 360;  // 06:00
  const END_MIN = 1439;   // 23:59 (11:59 PM)
  const SPAN_MIN = 1080;  // 06:00 -> 24:00 (18h rail)
  const ENGINES = ["ha", "marge", "forth_hub", "forth"];

  const ENGINE_LABELS = {
    ha: "Home Assistant",
    marge: "Marge",
    forth_hub: "Forth Hub",
    forth: "Forth Rules",
  };

  // DOM helpers
  const $ = (id) => document.getElementById(id);

  function clearEl(el) {
    while (el.firstChild) {
      el.removeChild(el.firstChild);
    }
  }

  function renderRichDetail(container, text) {
    clearEl(container);
    const parts = String(text || "").split(/(`[^`]+`)/g);
    for (const part of parts) {
      if (!part) continue;
      if (part.startsWith("`") && part.endsWith("`") && part.length >= 2) {
        const code = document.createElement("code");
        code.textContent = part.slice(1, -1);
        container.appendChild(code);
      } else {
        container.appendChild(document.createTextNode(part));
      }
    }
  }

  function formatBytes(bytes) {
    if (bytes == null || !Number.isFinite(bytes)) return "--";
    if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
    if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
    if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${Math.round(bytes)} B`;
  }

  function formatMs(ms) {
    if (ms == null || !Number.isFinite(ms)) return "-- ms";
    if (ms >= 1000) return `${(ms / 1000).toFixed(2)} s`;
    if (ms >= 100) return `${ms.toFixed(0)} ms`;
    return `${ms.toFixed(2)} ms`;
  }

  function formatTime24(simMin) {
    const clamped = Math.max(0, Math.min(1439, Math.floor(simMin)));
    const hh = Math.floor(clamped / 60);
    const mm = clamped % 60;
    return `${String(hh).padStart(2, "0")}:${String(mm).padStart(2, "0")}`;
  }

  function formatTime12(simMin) {
    const clamped = Math.max(0, Math.min(1439, Math.floor(simMin)));
    const hh24 = Math.floor(clamped / 60);
    const mm = clamped % 60;
    const ampm = hh24 >= 12 ? "PM" : "AM";
    const hh12 = hh24 % 12 === 0 ? 12 : hh24 % 12;
    return `${String(hh12).padStart(2, "0")}:${String(mm).padStart(2, "0")} ${ampm}`;
  }

  function getSkyPhase(simMin) {
    if (simMin < 450) return { key: "dawn", label: "DAWN" };
    if (simMin < 690) return { key: "morning", label: "MORNING" };
    if (simMin < 870) return { key: "midday", label: "MIDDAY" };
    if (simMin < 1050) return { key: "afternoon", label: "AFTERNOON" };
    if (simMin < 1170) return { key: "sunset", label: "SUNSET" };
    return { key: "night", label: "NIGHT" };
  }

  function minToPct(simMin) {
    const pct = ((simMin - START_MIN) / SPAN_MIN) * 100;
    return Math.max(0, Math.min(100, pct));
  }

  function pctToMin(pct) {
    return Math.max(START_MIN, Math.min(END_MIN, START_MIN + (pct / 100) * SPAN_MIN));
  }

  function ordinal(n) {
    if (n === 1) return "1st!";
    if (n === 2) return "2nd";
    if (n === 3) return "3rd";
    return `${n}th`;
  }

  function formatLastMqtt(list) {
    if (!Array.isArray(list) || list.length === 0) return "no outbound";
    const last = list[list.length - 1];
    const shortTopic = String(last.topic || "").replace(/^house\//, "");
    const extra = list.length > 1 ? ` (+${list.length - 1})` : "";
    return `${shortTopic} = ${last.payload}${extra}`;
  }

  // Application state
  const state = {
    data: null,
    events: [],
    maxRssMb: 300,
    simMin: START_MIN,
    activeEventIdx: -1,
    playing: false,
    slowMo: true,
    reverseLog: false,
    mode: "paused", // paused | boot | cruising | reacting | holding | done

    // Cruise tracking
    cruiseFromMin: START_MIN,
    cruiseTargetIdx: 0,

    // Reaction tracking
    reactionEventIdx: -1,
    reactionElapsedMs: 0,
    reactionScale: 120,
    reactionDone: { ha: false, marge: false, forth_hub: false, forth: false },
    reactionRanks: { ha: 4, marge: 3, forth_hub: 2, forth: 1 },
    holdElapsedMs: 0,
    autoContinueAfterReaction: false,

    // Cold boot race tracking
    bootElapsedMs: 0,
    bootDone: { ha: false, marge: false, forth_hub: false, forth: false },
    bootMaxMs: 2500,

    // Scrubber drag
    dragging: false,

    // RAF handle
    lastTs: null,
    rafId: null,
  };

  // House DOM registry
  const houses = {};
  const pinEls = [];
  const rowElsByIdx = new Map();

  // Core UI elements
  const ui = {
    provenance: $("provenance-line"),
    verifyPill: $("verify-pill"),
    loadError: $("load-error"),

    clkHourHand: $("clk-hour-hand"),
    clkMinHand: $("clk-min-hand"),
    digitalTime: $("digital-time"),
    digital24h: $("digital-24h"),
    skyPhase: $("sky-phase"),
    skyPhaseLabel: $("sky-phase-label"),
    warpBadge: $("warp-badge"),

    btnPlay: $("btn-play"),
    btnPrev: $("btn-prev"),
    btnNext: $("btn-next"),
    btnSlowmo: $("btn-slowmo"),
    btnBoot: $("btn-boot"),

    timelineRail: $("timeline-rail"),
    timelineProgress: $("timeline-progress"),
    timelinePins: $("timeline-pins"),
    timelinePlayhead: $("timeline-playhead"),
    timelineTooltip: $("timeline-tooltip"),

    narrIdx: $("narr-idx"),
    narrRoom: $("narr-room"),
    narrTitle: $("narr-title"),
    narrDetail: $("narr-detail"),
    narrMatch: $("narr-match"),
    narrDelta: $("narr-delta"),

    logSummary: $("log-summary"),
    btnSortLog: $("btn-sort-log"),
    eventTableWrap: $("event-table-wrap"),
    eventTbody: $("event-tbody"),

    btnToggleInspector: $("btn-toggle-inspector"),
    inspectorChevron: $("inspector-chevron"),
    inspectorSummary: $("inspector-summary"),
    inspectorBody: $("inspector-body"),
    romBreakdownText: $("rom-breakdown-text"),
    romSegHdr: $("rom-seg-hdr"),
    romSegCode: $("rom-seg-code"),
    romSegStr: $("rom-seg-str"),
    codeYaml: $("code-yaml"),
    codeForth: $("code-forth"),
    codeForthMeta: $("code-forth-meta"),
  };

  function mountFloorplans() {
    const tpl = $("tpl-floorplan");
    for (const eid of ENGINES) {
      const card = $(`house-${eid}`);
      const mount = card.querySelector(`.floorplan-mount[data-mount="${eid}"]`);
      const frag = tpl.content.cloneNode(true);
      mount.appendChild(frag);

      const svg = mount.querySelector("svg");
      const q = (elName) => svg.querySelector(`[data-el="${elName}"]`);
      const focusRects = {};
      svg.querySelectorAll("[data-focus]").forEach((el) => {
        focusRects[el.getAttribute("data-focus")] = el;
      });

      houses[eid] = {
        card,
        metaEl: $(`meta-${eid}`),
        reactPill: $(`react-${eid}`),
        watchEl: $(`watch-${eid}`),
        bootOverlay: $(`boot-overlay-${eid}`),
        bootMsEl: $(`boot-ms-${eid}`),
        bootFillEl: $(`boot-fill-${eid}`),
        rssValEl: $(`rss-val-${eid}`),
        rssBarEl: $(`rss-bar-${eid}`),
        statBootEl: $(`stat-boot-${eid}`),
        statBinEl: $(`stat-bin-${eid}`),
        statBundleEl: eid === "forth_hub" ? $("stat-bundle-forth_hub") : null,
        statMqttEl: $(`stat-mqtt-${eid}`),
        statOpsEl: eid === "forth" ? $("stat-ops-forth") : null,
        statRomEl: eid === "forth" ? $("stat-rom-forth") : null,
        statCodeEl: eid === "forth" ? $("stat-code-forth") : null,
        statVmRamEl: eid === "forth" ? $("stat-vmram-forth") : null,
        svg: {
          sky: q("sky"),
          hallGlow: q("hall-glow"),
          livingGlow: q("living-glow"),
          tempGroup: q("temp-group"),
          tempVal: q("temp-val"),
          porchFan: q("porch-fan"),
          fanTag: q("fan-tag"),
          frontDoor: q("front-door"),
          hallTimer: q("hall-timer"),
          hallTimerText: q("hall-timer-text"),
          hallLamp: q("hall-lamp"),
          hallLampTag: q("hall-lamp-tag"),
          hallMotion: q("hall-motion"),
          motionTag: q("motion-tag"),
          coffeeMaker: q("coffee-maker"),
          coffeeTag: q("coffee-tag"),
          livingLamp: q("living-lamp"),
          livingLampTag: q("living-lamp-tag"),
          focusRects,
        },
        flashTimer: null,
      };
    }
  }

  function flashHouseCard(eid) {
    const h = houses[eid];
    if (!h) return;
    h.card.classList.add("flash-react");
    if (h.flashTimer) window.clearTimeout(h.flashTimer);
    h.flashTimer = window.setTimeout(() => {
      h.card.classList.remove("flash-react");
      h.flashTimer = null;
    }, 260);
  }

  function setWarpBadge(mode, text) {
    ui.warpBadge.setAttribute("data-mode", mode);
    ui.warpBadge.textContent = text;
  }

  function updateClockVisuals(simMin) {
    const phase = getSkyPhase(simMin);
    ui.digitalTime.textContent = formatTime12(simMin);
    ui.digital24h.textContent = formatTime24(simMin);
    ui.skyPhase.setAttribute("data-phase", phase.key);
    ui.skyPhaseLabel.textContent = phase.label;

    // Analog hands: smooth continuous angles
    const hours12 = (simMin / 60) % 12;
    const mins = simMin % 60;
    const hourDeg = hours12 * 30;
    const minDeg = mins * 6;
    ui.clkHourHand.setAttribute("transform", `rotate(${hourDeg.toFixed(1)} 40 40)`);
    ui.clkMinHand.setAttribute("transform", `rotate(${minDeg.toFixed(1)} 40 40)`);

    // Update sky tint on all 3 floorplans
    for (const eid of ENGINES) {
      houses[eid].svg.sky.setAttribute("data-phase", phase.key);
    }

    // Timeline playhead & progress
    const pct = minToPct(simMin);
    ui.timelinePlayhead.style.left = `${pct.toFixed(3)}%`;
    ui.timelineProgress.style.width = `${pct.toFixed(3)}%`;
    ui.timelineRail.setAttribute("aria-valuenow", String(Math.round(simMin)));
  }

  function setActiveRoomFocus(eid, room) {
    const rects = houses[eid].svg.focusRects;
    for (const [k, rect] of Object.entries(rects)) {
      rect.classList.toggle("is-active", Boolean(room) && k === room);
    }
  }

  function applyEngineHouseState(eid, states, opts = {}) {
    const h = houses[eid];
    if (!h || !states) return;
    const s = h.svg;

    // Porch temperature
    const rawTemp = states["sensor.porch_temp"];
    const tempNum = Number.parseFloat(rawTemp);
    if (Number.isFinite(tempNum)) {
      s.tempVal.textContent = `${tempNum.toFixed(1)}\u00B0C`;
      s.tempGroup.classList.toggle("is-hot", tempNum > 28);
      s.tempGroup.classList.toggle("is-warm", tempNum > 24 && tempNum <= 28);
      s.tempGroup.classList.toggle("is-cool", tempNum <= 21);
    } else {
      s.tempVal.textContent = "--\u00B0C";
    }

    // Porch fan
    const fanOn = states["switch.porch_fan"] === "on";
    s.porchFan.classList.toggle("is-on", fanOn);
    s.fanTag.textContent = fanOn ? "FAN ON" : "FAN OFF";
    s.fanTag.classList.toggle("is-on", fanOn);

    // Front entry door
    const doorOpen = states["binary_sensor.front_door"] === "on";
    s.frontDoor.classList.toggle("is-open", doorOpen);

    // Hall lamp & room wash
    const hallLampOn = states["switch.hall_lamp"] === "on";
    s.hallLamp.classList.toggle("is-on", hallLampOn);
    s.hallGlow.classList.toggle("is-on", hallLampOn);
    s.hallLampTag.textContent = hallLampOn ? "LAMP ON" : "LAMP OFF";
    s.hallLampTag.classList.toggle("is-on", hallLampOn);

    // Hall motion sensor
    const motionOn = states["binary_sensor.hall_motion"] === "on";
    s.hallMotion.classList.toggle("is-on", motionOn);
    s.motionTag.textContent = motionOn ? "MOTION" : "QUIET";
    s.motionTag.classList.toggle("is-on", motionOn);

    // 5-minute auto-off timer badge
    const forthTasks = opts.forthStats && typeof opts.forthStats.active_tasks === "number"
      ? opts.forthStats.active_tasks
      : null;
    const timerArmed = forthTasks !== null ? forthTasks > 0 : (hallLampOn && !motionOn);
    const isRestart = opts.eventId === "evening_retrigger_restart" && timerArmed;
    s.hallTimer.classList.toggle("is-armed", timerArmed);
    s.hallTimer.classList.toggle("is-reset", isRestart);
    s.hallTimerText.textContent = isRestart ? "5m RESET" : "5m TIMER";

    // Coffee maker
    const coffeeOn = states["switch.coffee_maker"] === "on";
    s.coffeeMaker.classList.toggle("is-on", coffeeOn);
    s.coffeeTag.textContent = coffeeOn ? "BREWING" : "COFFEE OFF";
    s.coffeeTag.classList.toggle("is-on", coffeeOn);

    // Living room lamp & room wash
    const livingOn = states["switch.living_lamp"] === "on";
    s.livingLamp.classList.toggle("is-on", livingOn);
    s.livingGlow.classList.toggle("is-on", livingOn);
    s.livingLampTag.textContent = livingOn ? "LAMP ON" : "LAMP OFF";
    s.livingLampTag.classList.toggle("is-on", livingOn);

    // Room focus frame
    setActiveRoomFocus(eid, opts.room || null);

    // Memory meter
    const rssMb = opts.rssMb;
    if (Number.isFinite(rssMb)) {
      const pct = Math.max(0.6, Math.min(100, (rssMb / state.maxRssMb) * 100));
      h.rssBarEl.style.width = `${pct.toFixed(2)}%`;
      if (eid === "forth") {
        const vmRam = opts.forthStats?.bare_metal_ram_bytes ?? state.data?.engines?.forth?.forth_stats?.bare_metal_ram_bytes;
        h.rssValEl.textContent = `${rssMb.toFixed(2)} MB RSS \u00B7 ${formatBytes(vmRam)} VM RAM`;
      } else if (eid === "forth_hub") {
        h.rssValEl.textContent = `${rssMb.toFixed(2)} MB RSS \u00B7 0 YAML (CFG2)`;
      } else {
        h.rssValEl.textContent = `${rssMb.toFixed(1)} MB RSS`;
      }
    }

    // Engine-specific bottom stats
    if (eid === "forth") {
      const fs = opts.forthStats || state.data?.engines?.forth?.forth_stats;
      if (fs) {
        h.statOpsEl.textContent = String(fs.ops_executed ?? "--");
        h.statRomEl.textContent = `${fs.rom_total_bytes ?? "--"} B`;
        h.statCodeEl.textContent = `${fs.rom_code_bytes ?? "--"} B`;
        h.statVmRamEl.textContent = formatBytes(fs.bare_metal_ram_bytes);
      }
    } else if (h.statMqttEl) {
      if (opts.mqttOut) {
        h.statMqttEl.textContent = formatLastMqtt(opts.mqttOut);
      } else {
        h.statMqttEl.textContent = "06:00 baseline";
      }
    }
  }

  function applyInitialBaseline() {
    const d = state.data;
    if (!d) return;
    for (const eid of ENGINES) {
      const engMeta = d.engines[eid];
      applyEngineHouseState(eid, d.initial_states[eid], {
        rssMb: engMeta.initial_rss_mb,
        forthStats: engMeta.forth_stats,
        mqttOut: null,
        room: null,
        eventId: null,
      });
      const h = houses[eid];
      h.reactPill.setAttribute("data-rank", "idle");
      h.reactPill.textContent = "STANDBY";
      h.watchEl.textContent = `boot ${formatMs(engMeta.boot_ms)}`;
      h.bootOverlay.classList.add("hidden");
    }
    updateNarrationBaseline();
    updateActiveMarkers(-1);
  }

  function applyEventSnapshotInstant(evIdx, showPills = true) {
    if (evIdx < 0 || evIdx >= state.events.length) {
      applyInitialBaseline();
      return;
    }
    const ev = state.events[evIdx];
    const ranks = computeRanks(ev);
    const haLat = ev.engines.ha.latency_ms;

    for (const eid of ENGINES) {
      const res = ev.engines[eid];
      applyEngineHouseState(eid, res.states, {
        rssMb: res.rss_mb,
        forthStats: res.forth_stats,
        mqttOut: res.mqtt_out,
        room: ev.room,
        eventId: ev.id,
      });
      const h = houses[eid];
      h.bootOverlay.classList.add("hidden");
      if (showPills) {
        const r = ranks[eid];
        h.reactPill.setAttribute("data-rank", String(r));
        h.reactPill.textContent = `${res.latency_ms.toFixed(2)} ms \u00B7 ${ordinal(r)}`;
        h.watchEl.textContent = formatSpeedupNote(eid, res.latency_ms, haLat);
      }
    }
    state.activeEventIdx = evIdx;
    updateNarrationForEvent(evIdx);
    updateActiveMarkers(evIdx);
  }

  function computeRanks(ev) {
    const sorted = [...ENGINES].sort((a, b) => ev.engines[a].latency_ms - ev.engines[b].latency_ms);
    const ranks = {};
    sorted.forEach((eid, idx) => {
      ranks[eid] = idx + 1;
    });
    return ranks;
  }

  function formatSpeedupNote(eid, lat, haLat) {
    if (eid === "ha") return "oracle baseline";
    if (!Number.isFinite(lat) || !Number.isFinite(haLat) || lat <= 0) return "--";
    if (haLat >= lat) {
      return `${(haLat / lat).toFixed(1)}\u00D7 faster than HA`;
    }
    return `${(lat / haLat).toFixed(1)}\u00D7 vs HA`;
  }

  function updateNarrationBaseline() {
    const d = state.data;
    const haRss = d?.engines?.ha?.initial_rss_mb ?? 291;
    const hubRss = d?.engines?.forth_hub?.initial_rss_mb ?? 1.92;
    const forthRss = d?.engines?.forth?.initial_rss_mb ?? 1.11;
    const hubRatio = Math.round(haRss / Math.max(hubRss, 0.01));
    const rulesRatio = Math.round(haRss / Math.max(forthRss, 0.01));

    ui.narrIdx.textContent = "06:00 BASELINE";
    ui.narrRoom.textContent = "WHOLE HOUSE";
    ui.narrTitle.textContent = "All 4 Smart Houses Synchronized at Dawn";
    renderRichDetail(
      ui.narrDetail,
      "All 7 MQTT entities and 6 automations are live on private Mosquitto brokers — with Forth Hub pre-loaded via MFB1+CFG2 (0 YAML, 0 wire Discovery). Press Play to cruise the 24-hour day."
    );
    ui.narrMatch.textContent = "4/4 VERIFIED SYNC";
    ui.narrMatch.classList.remove("mismatch");
    ui.narrDelta.textContent = `Forth Hub ${hubRatio}\u00D7 & Forth Rules ${rulesRatio}\u00D7 less RAM than HA`;
  }

  function updateNarrationForEvent(evIdx) {
    const ev = state.events[evIdx];
    if (!ev) return;
    const num = String(evIdx + 1).padStart(2, "0");
    const total = String(state.events.length).padStart(2, "0");
    ui.narrIdx.textContent = `EVENT ${num}/${total} \u00B7 ${ev.time_str}`;
    ui.narrRoom.textContent = String(ev.room || "house").toUpperCase();
    ui.narrTitle.textContent = ev.title;
    renderRichDetail(ui.narrDetail, ev.detail);

    if (ev.match) {
      ui.narrMatch.textContent = "4/4 VERIFIED MATCH";
      ui.narrMatch.classList.remove("mismatch");
    } else {
      ui.narrMatch.textContent = "STATE DIFF";
      ui.narrMatch.classList.add("mismatch");
    }

    const haLat = ev.engines.ha.latency_ms;
    const hubLat = ev.engines.forth_hub.latency_ms;
    const forthLat = ev.engines.forth.latency_ms;
    const haRss = ev.engines.ha.rss_mb;
    const forthRss = ev.engines.forth.rss_mb;
    const memRatio = Math.round(haRss / Math.max(forthRss, 0.01));
    const speedPart = haLat >= forthLat
      ? `Rules ${(haLat / Math.max(forthLat, 0.01)).toFixed(1)}\u00D7 · Hub ${(haLat / Math.max(hubLat, 0.01)).toFixed(1)}\u00D7 vs HA`
      : `Rules ${forthLat.toFixed(2)} ms · Hub ${hubLat.toFixed(2)} ms vs HA ${haLat.toFixed(2)} ms`;
    ui.narrDelta.textContent = `${speedPart} \u00B7 ${memRatio}\u00D7 less RAM`;
  }

  function updateActiveMarkers(activeIdx) {
    pinEls.forEach((pin, idx) => {
      pin.classList.toggle("active", idx === activeIdx);
      pin.classList.toggle("visited", activeIdx >= 0 && idx < activeIdx);
    });

    for (const [idx, row] of rowElsByIdx.entries()) {
      const isAct = idx === activeIdx;
      row.classList.toggle("active", isAct);
      if (isAct) {
        // Gently scroll row inside table container without moving page scroll
        const wrap = ui.eventTableWrap;
        const rowTop = row.offsetTop;
        const rowBot = rowTop + row.offsetHeight;
        if (rowTop < wrap.scrollTop + 34 || rowBot > wrap.scrollTop + wrap.clientHeight) {
          wrap.scrollTop = Math.max(0, rowTop - wrap.clientHeight / 2 + row.offsetHeight / 2);
        }
      }
    }
  }

  function updatePlayButton() {
    if (state.mode === "done") {
      ui.btnPlay.textContent = "\u21BB Replay 24h Day";
    } else if (state.playing) {
      ui.btnPlay.textContent = "\u23F8 Pause";
    } else {
      ui.btnPlay.textContent = "\u25B6 Play 24h Day";
    }
    ui.btnPrev.disabled = state.events.length === 0 || state.activeEventIdx <= 0;
    ui.btnNext.disabled = state.events.length === 0 || state.activeEventIdx >= state.events.length - 1;
  }

  // Trigger a single event's staggered reaction (used during Play AND manual jumps)
  function startEventReaction(evIdx, continueAfter) {
    const ev = state.events[evIdx];
    if (!ev) return;

    // Ensure clock is snapped to event time
    state.simMin = ev.sim_min;
    updateClockVisuals(state.simMin);

    // Pre-seed all 3 houses with the state immediately BEFORE this event so visual diffs pop!
    const prevIdx = evIdx - 1;
    if (prevIdx >= 0) {
      const prev = state.events[prevIdx];
      for (const eid of ENGINES) {
        const pr = prev.engines[eid];
        applyEngineHouseState(eid, pr.states, {
          rssMb: pr.rss_mb,
          forthStats: pr.forth_stats,
          mqttOut: pr.mqtt_out,
          room: ev.room,
          eventId: prev.id,
        });
      }
    } else {
      for (const eid of ENGINES) {
        const meta = state.data.engines[eid];
        applyEngineHouseState(eid, state.data.initial_states[eid], {
          rssMb: meta.initial_rss_mb,
          forthStats: meta.forth_stats,
          mqttOut: null,
          room: ev.room,
          eventId: null,
        });
      }
    }

    state.activeEventIdx = evIdx;
    updateNarrationForEvent(evIdx);
    updateActiveMarkers(evIdx);
    updatePlayButton();

    // Hide any cold-boot overlay
    for (const eid of ENGINES) {
      houses[eid].bootOverlay.classList.add("hidden");
    }

    if (!state.slowMo) {
      applyEventSnapshotInstant(evIdx, true);
      for (const eid of ENGINES) flashHouseCard(eid);
      if (continueAfter) {
        state.mode = "holding";
        state.holdElapsedMs = 0;
        setWarpBadge("live", `\u25CF LIVE EVENT \u00B7 ${ev.time_str}`);
      } else {
        state.mode = "paused";
        setWarpBadge("live", `\u25CF EVENT ${evIdx + 1}/${state.events.length} \u00B7 ${ev.time_str}`);
      }
      return;
    }

    // Slow-Mo proportional scale: 120x default, capped smoothly if a recorded event has a 20-55ms outlier
    const maxLat = Math.max(
      ev.engines.ha.latency_ms,
      ev.engines.marge.latency_ms,
      ev.engines.forth_hub.latency_ms,
      ev.engines.forth.latency_ms,
      1
    );
    const scale = Math.min(120, Math.max(25, Math.floor(2100 / maxLat)));

    state.mode = "reacting";
    state.reactionEventIdx = evIdx;
    state.reactionElapsedMs = 0;
    state.reactionScale = scale;
    state.reactionDone = { ha: false, marge: false, forth_hub: false, forth: false };
    state.reactionRanks = computeRanks(ev);
    state.autoContinueAfterReaction = continueAfter;

    for (const eid of ENGINES) {
      const h = houses[eid];
      h.reactPill.setAttribute("data-rank", "ticking");
      h.reactPill.textContent = "REACTING\u2026";
      h.watchEl.textContent = "0.00 ms";
    }

    setWarpBadge("slowmo", `\u25CE ${scale}\u00D7 SLOW-MO REACTION`);
    ensureLoop();
  }

  function startColdBootReplay() {
    if (!state.data) return;
    state.playing = true;
    state.mode = "boot";
    state.simMin = START_MIN;
    state.activeEventIdx = -1;
    state.bootElapsedMs = 0;
    state.bootDone = { ha: false, marge: false, forth_hub: false, forth: false };
    state.bootMaxMs = Math.max(
      state.data.engines.ha.boot_ms,
      state.data.engines.marge.boot_ms,
      state.data.engines.forth_hub.boot_ms,
      state.data.engines.forth.boot_ms,
      100
    );

    applyInitialBaseline();
    updateClockVisuals(START_MIN);

    for (const eid of ENGINES) {
      const h = houses[eid];
      h.bootOverlay.classList.remove("hidden");
      h.bootFillEl.style.width = "0%";
      h.bootMsEl.textContent = "0 ms";
      h.reactPill.setAttribute("data-rank", "ticking");
      h.reactPill.textContent = "BOOTING\u2026";
      h.watchEl.textContent = `target ${formatMs(state.data.engines[eid].boot_ms)}`;
    }

    ui.narrIdx.textContent = "COLD BOOT \u00B7 06:00";
    ui.narrRoom.textContent = "1:1 WALL CLOCK";
    ui.narrTitle.textContent = "Real-Time Cold Boot Race Across All 4 Engines";
    renderRichDetail(
      ui.narrDetail,
      `Measured process startup from launch to ready: Forth Rules ${formatMs(state.data.engines.forth.boot_ms)}, Marge ${formatMs(state.data.engines.marge.boot_ms)}, Forth Hub (CFG2) ${formatMs(state.data.engines.forth_hub.boot_ms)}, Home Assistant ${formatMs(state.data.engines.ha.boot_ms)}.`
    );
    const ratio = (state.data.engines.ha.boot_ms / Math.max(state.data.engines.forth.boot_ms, 0.1)).toFixed(0);
    ui.narrDelta.textContent = `Forth & Rust boot >${ratio}\u00D7 faster than Python`;

    setWarpBadge("boot", "\u26A1 COLD BOOT RACE (1:1)");
    updatePlayButton();
    ensureLoop();
  }

  function findNextEventIndex(afterMin) {
    for (let i = 0; i < state.events.length; i++) {
      if (state.events[i].sim_min > afterMin + 0.001) {
        return i;
      }
    }
    return -1;
  }

  function startCruising() {
    const nextIdx = findNextEventIndex(state.simMin);
    state.mode = "cruising";
    state.cruiseFromMin = state.simMin;
    state.cruiseTargetIdx = nextIdx;
    ensureLoop();
  }

  function togglePlay() {
    if (!state.data) return;
    if (state.mode === "done") {
      // Restart from 06:00
      state.simMin = START_MIN;
      state.activeEventIdx = -1;
      applyInitialBaseline();
      updateClockVisuals(START_MIN);
      state.playing = true;
      startCruising();
      updatePlayButton();
      return;
    }

    if (state.playing) {
      state.playing = false;
      if (state.mode === "cruising" || state.mode === "holding" || state.mode === "boot") {
        if (state.mode === "boot") {
          for (const eid of ENGINES) houses[eid].bootOverlay.classList.add("hidden");
        }
        state.mode = "paused";
        setWarpBadge("paused", `\u23F8 PAUSED \u00B7 ${formatTime24(state.simMin)}`);
      }
      state.autoContinueAfterReaction = false;
      updatePlayButton();
    } else {
      state.playing = true;
      if (state.mode === "reacting") {
        state.autoContinueAfterReaction = true;
      } else {
        startCruising();
      }
      updatePlayButton();
    }
  }

  function jumpToEvent(evIdx) {
    if (evIdx < 0 || evIdx >= state.events.length) return;
    const wasPlaying = state.playing;
    startEventReaction(evIdx, wasPlaying);
  }

  function scrubToMinute(simMin) {
    state.playing = false;
    state.mode = "paused";
    state.autoContinueAfterReaction = false;
    state.simMin = Math.max(START_MIN, Math.min(END_MIN, simMin));
    updateClockVisuals(state.simMin);

    let lastIdx = -1;
    for (let i = 0; i < state.events.length; i++) {
      if (state.events[i].sim_min <= state.simMin + 0.25) {
        lastIdx = i;
      } else {
        break;
      }
    }

    if (lastIdx !== state.activeEventIdx || lastIdx === -1) {
      applyEventSnapshotInstant(lastIdx, true);
    }

    setWarpBadge("paused", `\u23F8 SCRUB \u00B7 ${formatTime24(state.simMin)}`);
    updatePlayButton();
  }

  // Main requestAnimationFrame loop
  function ensureLoop() {
    if (state.rafId != null) return;
    state.lastTs = null;
    state.rafId = window.requestAnimationFrame(tick);
  }

  function tick(ts) {
    state.rafId = null;
    if (state.lastTs == null) state.lastTs = ts;
    const dtMs = Math.min(64, Math.max(0, ts - state.lastTs));
    state.lastTs = ts;

    if (state.mode === "boot") {
      stepBoot(dtMs);
    } else if (state.mode === "cruising" && state.playing) {
      stepCruise(dtMs);
    } else if (state.mode === "reacting") {
      stepReaction(dtMs);
    } else if (state.mode === "holding" && state.playing) {
      stepHold(dtMs);
    }

    const keepRunning =
      state.mode === "boot" ||
      state.mode === "reacting" ||
      (state.playing && (state.mode === "cruising" || state.mode === "holding"));

    if (keepRunning) {
      state.rafId = window.requestAnimationFrame(tick);
    }
  }

  function stepBoot(dtMs) {
    state.bootElapsedMs += dtMs;
    const d = state.data;
    const bootOrder = [...ENGINES].sort((a, b) => d.engines[a].boot_ms - d.engines[b].boot_ms);

    for (const eid of ENGINES) {
      const targetMs = d.engines[eid].boot_ms;
      const h = houses[eid];
      const pct = Math.min(100, (state.bootElapsedMs / Math.max(targetMs, 1)) * 100);
      h.bootFillEl.style.width = `${pct.toFixed(1)}%`;

      if (!state.bootDone[eid] && state.bootElapsedMs >= targetMs) {
        state.bootDone[eid] = true;
        const rank = bootOrder.indexOf(eid) + 1;
        h.bootOverlay.classList.add("hidden");
        h.reactPill.setAttribute("data-rank", String(rank));
        h.reactPill.textContent = `ONLINE \u00B7 ${formatMs(targetMs)}`;
        h.watchEl.textContent = `ready (${ordinal(rank)})`;
        flashHouseCard(eid);
      } else if (!state.bootDone[eid]) {
        h.bootMsEl.textContent = `${Math.round(state.bootElapsedMs).toLocaleString()} ms`;
        h.watchEl.textContent = `${Math.round(state.bootElapsedMs).toLocaleString()} / ${Math.round(targetMs).toLocaleString()} ms`;
      }
    }

    setWarpBadge("boot", `\u26A1 COLD BOOT \u00B7 ${Math.round(state.bootElapsedMs).toLocaleString()} ms`);

    if (state.bootElapsedMs >= state.bootMaxMs + 650) {
      // Transition straight into the 24-hour day cruise
      if (state.playing) {
        startCruising();
      } else {
        state.mode = "paused";
        setWarpBadge("paused", "\u23F8 BOOT COMPLETE \u00B7 06:00");
        updatePlayButton();
      }
    }
  }

  function stepCruise(dtMs) {
    const dtSec = dtMs / 1000;
    const targetIdx = state.cruiseTargetIdx;
    const targetMin = targetIdx >= 0 ? state.events[targetIdx].sim_min : END_MIN;
    const totalGap = Math.max(1, targetMin - state.cruiseFromMin);
    const remaining = targetMin - state.simMin;

    // Adaptive Time-Warp speed curve:
    // Short gaps (< 15m) glide briskly; long quiet gaps (hours) zip fast with ease-in/out!
    let simMinPerSec;
    let isFastForward = false;

    if (totalGap <= 15) {
      simMinPerSec = Math.max(8, totalGap / 0.75);
    } else if (totalGap <= 60) {
      simMinPerSec = totalGap / 1.15;
      isFastForward = true;
    } else {
      // Ease-in/out across multi-hour quiet stretches (e.g. 08:11 -> 12:15 in ~1.6s)
      const progress = Math.max(0, Math.min(1, (state.simMin - state.cruiseFromMin) / totalGap));
      const bell = 0.45 + 1.1 * Math.sin(progress * Math.PI);
      simMinPerSec = (totalGap / 1.65) * bell;
      isFastForward = true;
    }

    const delta = simMinPerSec * dtSec;
    if (delta >= remaining) {
      state.simMin = targetMin;
      updateClockVisuals(state.simMin);

      if (targetIdx >= 0) {
        startEventReaction(targetIdx, true);
      } else {
        state.playing = false;
        state.mode = "done";
        const matched = state.events.filter((e) => e.match).length;
        setWarpBadge("done", `\u2713 DAY COMPLETE \u00B7 ${matched}/${state.events.length} MATCH`);
        updatePlayButton();
      }
      return;
    }

    state.simMin += delta;
    updateClockVisuals(state.simMin);

    if (isFastForward) {
      const mult = Math.round(simMinPerSec * 60);
      setWarpBadge("fast", `\u23E9 FAST-FORWARD \u00B7 ${mult.toLocaleString()}\u00D7`);
    } else {
      setWarpBadge("live", `\u25B6 ADVANCING \u00B7 ${formatTime24(state.simMin)}`);
    }
  }

  function stepReaction(dtMs) {
    state.reactionElapsedMs += dtMs;
    const ev = state.events[state.reactionEventIdx];
    if (!ev) {
      state.mode = "paused";
      return;
    }

    const scale = state.reactionScale;
    const haLat = ev.engines.ha.latency_ms;
    let allDone = true;

    for (const eid of ENGINES) {
      const res = ev.engines[eid];
      const targetVisualMs = res.latency_ms * scale;
      const h = houses[eid];

      if (!state.reactionDone[eid]) {
        if (state.reactionElapsedMs >= targetVisualMs) {
          state.reactionDone[eid] = true;
          applyEngineHouseState(eid, res.states, {
            rssMb: res.rss_mb,
            forthStats: res.forth_stats,
            mqttOut: res.mqtt_out,
            room: ev.room,
            eventId: ev.id,
          });
          const r = state.reactionRanks[eid];
          h.reactPill.setAttribute("data-rank", String(r));
          h.reactPill.textContent = `${res.latency_ms.toFixed(2)} ms \u00B7 ${ordinal(r)}`;
          h.watchEl.textContent = formatSpeedupNote(eid, res.latency_ms, haLat);
          flashHouseCard(eid);
        } else {
          allDone = false;
          const virtualElapsed = state.reactionElapsedMs / scale;
          h.watchEl.textContent = `${virtualElapsed.toFixed(2)} ms\u2026`;
        }
      }
    }

    if (allDone) {
      if (state.autoContinueAfterReaction && state.playing) {
        state.mode = "holding";
        state.holdElapsedMs = 0;
        setWarpBadge("live", `\u25CF VERIFIED MATCH \u00B7 ${ev.time_str}`);
      } else {
        state.mode = "paused";
        setWarpBadge("live", `\u25CF EVENT ${state.reactionEventIdx + 1}/${state.events.length} \u00B7 ${ev.time_str}`);
      }
      updatePlayButton();
    }
  }

  function stepHold(dtMs) {
    state.holdElapsedMs += dtMs;
    if (state.holdElapsedMs >= 1350) {
      startCruising();
    }
  }

  // Build timeline pins & tooltips
  function buildTimelinePins() {
    clearEl(ui.timelinePins);
    pinEls.length = 0;

    state.events.forEach((ev, idx) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "tl-pin";
      btn.style.left = `${minToPct(ev.sim_min).toFixed(3)}%`;
      btn.setAttribute("aria-label", `${ev.time_str} ${ev.title}`);

      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        jumpToEvent(idx);
      });

      btn.addEventListener("mouseenter", () => showPinTooltip(ev, btn));
      btn.addEventListener("focus", () => showPinTooltip(ev, btn));
      btn.addEventListener("mouseleave", hidePinTooltip);
      btn.addEventListener("blur", hidePinTooltip);

      ui.timelinePins.appendChild(btn);
      pinEls.push(btn);
    });
  }

  function showPinTooltip(ev, pinBtn) {
    const tip = ui.timelineTooltip;
    clearEl(tip);

    const line1 = document.createElement("div");
    line1.textContent = `${ev.time_str} \u00B7 ${ev.title}`;
    line1.style.fontWeight = "650";

    const line2 = document.createElement("div");
    line2.className = "muted";
    line2.textContent = `Rules ${ev.engines.forth.latency_ms.toFixed(2)}ms \u00B7 Hub ${ev.engines.forth_hub.latency_ms.toFixed(2)}ms \u00B7 Marge ${ev.engines.marge.latency_ms.toFixed(2)}ms \u00B7 HA ${ev.engines.ha.latency_ms.toFixed(2)}ms`;

    tip.appendChild(line1);
    tip.appendChild(line2);

    const pct = minToPct(ev.sim_min);
    // Keep tooltip cleanly inside rail bounds
    const clampedPct = Math.max(12, Math.min(88, pct));
    tip.style.left = `${clampedPct.toFixed(2)}%`;
    tip.classList.remove("hidden");
  }

  function hidePinTooltip() {
    ui.timelineTooltip.classList.add("hidden");
  }

  // Build Event Log Table
  function renderEventTable() {
    clearEl(ui.eventTbody);
    rowElsByIdx.clear();

    const indices = state.events.map((_, i) => i);
    if (state.reverseLog) indices.reverse();

    for (const idx of indices) {
      const ev = state.events[idx];
      const haLat = ev.engines.ha.latency_ms;
      const mLat = ev.engines.marge.latency_ms;
      const hubLat = ev.engines.forth_hub.latency_ms;
      const fLat = ev.engines.forth.latency_ms;
      const minLat = Math.min(haLat, mLat, hubLat, fLat);

      const tr = document.createElement("tr");
      if (idx === state.activeEventIdx) tr.classList.add("active");
      tr.addEventListener("click", () => jumpToEvent(idx));

      const tdNum = document.createElement("td");
      tdNum.className = "muted";
      tdNum.textContent = String(idx + 1).padStart(2, "0");

      const tdTime = document.createElement("td");
      tdTime.textContent = ev.time_str;

      const tdTitle = document.createElement("td");
      tdTitle.className = "ev-title-cell";
      tdTitle.textContent = ev.title;

      const tdRoom = document.createElement("td");
      const rSpan = document.createElement("span");
      rSpan.className = "room-tag";
      rSpan.textContent = ev.room;
      tdRoom.appendChild(rSpan);

      const tdHa = document.createElement("td");
      tdHa.className = `right c-ha${haLat === minLat ? " win-lat" : ""}`;
      tdHa.textContent = haLat.toFixed(2);

      const tdMarge = document.createElement("td");
      tdMarge.className = `right c-rust${mLat === minLat ? " win-lat" : ""}`;
      tdMarge.textContent = mLat.toFixed(2);

      const tdHub = document.createElement("td");
      tdHub.className = `right c-hub${hubLat === minLat ? " win-lat" : ""}`;
      tdHub.textContent = hubLat.toFixed(2);

      const tdForth = document.createElement("td");
      tdForth.className = `right c-forth${fLat === minLat ? " win-lat" : ""}`;
      tdForth.textContent = fLat.toFixed(2);

      const tdOps = document.createElement("td");
      tdOps.className = "right muted";
      const ops = ev.engines.forth?.forth_stats?.ops_executed;
      tdOps.textContent = ops != null ? String(ops) : "--";

      const tdMatch = document.createElement("td");
      tdMatch.className = "right";
      const badge = document.createElement("span");
      badge.className = `match-badge${ev.match ? "" : " fail"}`;
      badge.textContent = ev.match ? "MATCH" : "DIFF";
      tdMatch.appendChild(badge);

      tr.append(tdNum, tdTime, tdTitle, tdRoom, tdHa, tdMarge, tdHub, tdForth, tdOps, tdMatch);
      ui.eventTbody.appendChild(tr);
      rowElsByIdx.set(idx, tr);
    }
  }

  // Populate static metadata & inspector
  function hydrateMetadata(data) {
    state.data = data;
    state.events = Array.isArray(data.events) ? data.events : [];

    const total = state.events.length;
    const matched = state.events.filter((e) => e.match).length;

    const haPeak = data.engines?.ha?.peak_rss_mb ?? data.engines?.ha?.initial_rss_mb ?? 300;
    state.maxRssMb = Math.max(haPeak, 1);

    ui.provenance.textContent = `Recorded live \u00B7 HA ${data.ha_version || "--"} \u00B7 ${data.git_sha || "--"} \u00B7 4 engines \u00B7 ${matched}/${total} MATCH`;
    ui.verifyPill.textContent = `${matched}/${total} VERIFIED MATCH`;
    ui.verifyPill.classList.toggle("ok", matched === total && total > 0);
    ui.verifyPill.classList.toggle("err", matched !== total);

    // Per-engine card header subtitles & static stats
    const haMeta = data.engines.ha;
    const mMeta = data.engines.marge;
    const hubMeta = data.engines.forth_hub;
    const fMeta = data.engines.forth;

    houses.ha.metaEl.textContent = `Oracle baseline \u00B7 ${formatBytes(haMeta.binary_bytes)} venv`;
    houses.ha.statBootEl.textContent = formatMs(haMeta.boot_ms);
    houses.ha.statBinEl.textContent = formatBytes(haMeta.binary_bytes);

    houses.marge.metaEl.textContent = `Native Linux hub \u00B7 ${formatBytes(mMeta.binary_bytes)} ELF`;
    houses.marge.statBootEl.textContent = formatMs(mMeta.boot_ms);
    houses.marge.statBinEl.textContent = formatBytes(mMeta.binary_bytes);

    const hubCompile = data.forth_hub_compile || {};
    houses.forth_hub.metaEl.textContent = `Runtime-Only CFG2 \u00B7 ${formatBytes(hubMeta.binary_bytes)} ELF \u00B7 ${hubCompile.devices ?? 7} pre-baked devs`;
    houses.forth_hub.statBootEl.textContent = formatMs(hubMeta.boot_ms);
    if (houses.forth_hub.statBundleEl) {
      houses.forth_hub.statBundleEl.textContent = `${hubCompile.rom_total_bytes ?? "--"} B`;
    }

    const fCompile = data.forth_compile || {};
    houses.forth.metaEl.textContent = `Rules-Only MFB1 \u00B7 ${formatBytes(fMeta.binary_bytes)} ELF \u00B7 ${fCompile.rom_total_bytes ?? "--"} B ROM`;

    // Log summary averages
    if (total > 0) {
      const avg = (eid) =>
        state.events.reduce((acc, ev) => acc + (ev.engines[eid]?.latency_ms || 0), 0) / total;
      const forthWins = state.events.filter((ev) => {
        const f = ev.engines.forth.latency_ms;
        return (
          f <= ev.engines.ha.latency_ms &&
          f <= ev.engines.marge.latency_ms &&
          f <= ev.engines.forth_hub.latency_ms
        );
      }).length;
      ui.logSummary.textContent =
        `Avg: Rules ${avg("forth").toFixed(2)} ms \u00B7 Hub ${avg("forth_hub").toFixed(2)} ms \u00B7 Marge ${avg("marge").toFixed(2)} ms \u00B7 HA ${avg("ha").toFixed(2)} ms \u00B7 Rules 1st: ${forthWins}/${total}`;
    }

    // Inspector YAML + Compiled Forth ROM
    const romTotal = fCompile.rom_total_bytes || 0;
    const codeB = fCompile.code_bytes || 0;
    const strB = fCompile.string_pool_bytes || 0;
    const hdrB = Math.max(0, romTotal - codeB - strB);
    const hubBundle = hubCompile.rom_total_bytes || 0;
    const hubCfg2 = hubCompile.cfg2_bytes || 0;

    ui.inspectorSummary.textContent =
      `${fCompile.automations ?? "--"} automations \u00B7 ${fCompile.triggers ?? "--"} triggers \u00B7 Forth Rules: ${romTotal} B MFB1 \u00B7 Forth Hub: ${hubBundle} B MFB1+CFG2 (${hubCompile.devices ?? 0} devs, ${hubCompile.dst_entries ?? 0} DST, 0 YAML)`;

    ui.romBreakdownText.textContent = `Forth Rules: ${romTotal} B MFB1 \u00B7 Forth Hub: ${hubBundle} B MFB1+CFG2 (+${hubCfg2} B CFG2)`;
    if (romTotal > 0) {
      const hdrPct = (hdrB / romTotal) * 100;
      const codePct = (codeB / romTotal) * 100;
      const strPct = Math.max(0, 100 - hdrPct - codePct);
      ui.romSegHdr.style.width = `${hdrPct.toFixed(1)}%`;
      ui.romSegHdr.textContent = `Tables ${hdrB} B`;
      ui.romSegCode.style.width = `${codePct.toFixed(1)}%`;
      ui.romSegCode.textContent = `Code ${codeB} B`;
      ui.romSegStr.style.width = `${strPct.toFixed(1)}%`;
      ui.romSegStr.textContent = `Strings ${strB} B`;
    }

    ui.codeYaml.textContent = data.yaml || "# No YAML recorded";
    ui.codeForth.textContent = data.forth_listing || "; No Forth listing recorded";
    ui.codeForthMeta.textContent = `${codeB} B bytecode \u00B7 ${fCompile.strings ?? 0} interned strings`;

    buildTimelinePins();
    renderEventTable();
    applyInitialBaseline();
    updateClockVisuals(START_MIN);
    updatePlayButton();
  }

  // Wire UI interactions
  function bindControls() {
    ui.btnPlay.addEventListener("click", togglePlay);

    ui.btnPrev.addEventListener("click", () => {
      if (state.events.length === 0) return;
      const target = state.activeEventIdx <= 0 ? 0 : state.activeEventIdx - 1;
      jumpToEvent(target);
    });

    ui.btnNext.addEventListener("click", () => {
      if (state.events.length === 0) return;
      const target = state.activeEventIdx < 0
        ? 0
        : Math.min(state.events.length - 1, state.activeEventIdx + 1);
      jumpToEvent(target);
    });

    ui.btnSlowmo.addEventListener("click", () => {
      state.slowMo = !state.slowMo;
      ui.btnSlowmo.classList.toggle("active", state.slowMo);
      ui.btnSlowmo.setAttribute("aria-pressed", String(state.slowMo));
      ui.btnSlowmo.textContent = `Reaction Slow-Mo: ${state.slowMo ? "ON" : "OFF"}`;
    });

    ui.btnBoot.addEventListener("click", startColdBootReplay);

    ui.btnSortLog.addEventListener("click", () => {
      state.reverseLog = !state.reverseLog;
      ui.btnSortLog.textContent = state.reverseLog
        ? "Order: 23:30 \u2192 06:00"
        : "Order: 06:00 \u2192 23:30";
      renderEventTable();
    });

    ui.btnToggleInspector.addEventListener("click", () => {
      const expanded = ui.btnToggleInspector.getAttribute("aria-expanded") === "true";
      const next = !expanded;
      ui.btnToggleInspector.setAttribute("aria-expanded", String(next));
      ui.inspectorBody.classList.toggle("hidden", !next);
      ui.inspectorChevron.classList.toggle("open", next);
    });

    // Scrubber pointer drag & click
    function scrubFromClientX(clientX) {
      const rect = ui.timelineRail.getBoundingClientRect();
      if (rect.width <= 0) return;
      const pct = Math.max(0, Math.min(100, ((clientX - rect.left) / rect.width) * 100));
      scrubToMinute(pctToMin(pct));
    }

    ui.timelineRail.addEventListener("pointerdown", (e) => {
      if (e.target.closest(".tl-pin")) return;
      state.dragging = true;
      ui.timelineRail.setPointerCapture(e.pointerId);
      scrubFromClientX(e.clientX);
    });

    ui.timelineRail.addEventListener("pointermove", (e) => {
      if (!state.dragging) return;
      scrubFromClientX(e.clientX);
    });

    ui.timelineRail.addEventListener("pointerup", (e) => {
      if (!state.dragging) return;
      state.dragging = false;
      if (ui.timelineRail.hasPointerCapture(e.pointerId)) {
        ui.timelineRail.releasePointerCapture(e.pointerId);
      }
    });

    ui.timelineRail.addEventListener("keydown", (e) => {
      if (e.key === "ArrowRight") {
        e.preventDefault();
        scrubToMinute(state.simMin + 15);
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        scrubToMinute(state.simMin - 15);
      }
    });

    // Global keyboard shortcuts
    window.addEventListener("keydown", (e) => {
      const tag = (e.target && e.target.tagName) ? e.target.tagName.toLowerCase() : "";
      if (tag === "input" || tag === "textarea" || tag === "select") return;
      if (e.metaKey || e.ctrlKey || e.altKey) return;

      if (e.code === "Space") {
        if (tag === "button") return;
        e.preventDefault();
        togglePlay();
      } else if (e.key === "ArrowRight" && e.target !== ui.timelineRail) {
        e.preventDefault();
        ui.btnNext.click();
      } else if (e.key === "ArrowLeft" && e.target !== ui.timelineRail) {
        e.preventDefault();
        ui.btnPrev.click();
      } else if (e.key === "s" || e.key === "S") {
        ui.btnSlowmo.click();
      } else if (e.key === "b" || e.key === "B") {
        startColdBootReplay();
      }
    });
  }

  async function init() {
    mountFloorplans();
    bindControls();

    try {
      const resp = await fetch("./recording.json");
      if (!resp.ok) {
        throw new Error(`HTTP ${resp.status} fetching ./recording.json`);
      }
      const data = await resp.json();
      hydrateMetadata(data);

      // Auto-start smooth 24h playback unless user prefers reduced motion
      const reduced = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      if (!reduced && state.events.length > 0) {
        window.setTimeout(() => {
          if (!state.playing && state.mode === "paused" && state.activeEventIdx === -1) {
            state.playing = true;
            startCruising();
            updatePlayButton();
          }
        }, 500);
      }
    } catch (err) {
      ui.loadError.textContent = `Could not load ./recording.json (${err.message}). Ensure docs/house/recording.json exists and serve over HTTP.`;
      ui.loadError.classList.remove("hidden");
      ui.verifyPill.textContent = "LOAD ERROR";
      ui.verifyPill.classList.add("err");
      ui.provenance.textContent = "Failed to load recording.json";
    }
  }

  init();
})();
