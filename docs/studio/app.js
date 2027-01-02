// Marge Browser WASM Studio — Pure ES6 JS, zero CDN dependencies, zero innerHTML.

const PRESETS = {
  "split-smart-home": `# Config-Time vs. Runtime-Only Split Demo
# Compiled in the browser (WASM) into ONE MFB1+CFG2 binary bundle:
#   - devices.json (MQTT ~ base topics, abbreviations, JSON paths)
#   - helpers.yaml (input_boolean, input_number, input_select)
#   - America/Denver 10-year DST offset table (zero TZDB on device!)
- id: porch_heat_alert
  alias: Porch temp high turns on lamp and logs mode
  trigger:
    - platform: numeric_state
      entity_id: sensor.porch_temp
      above: 28
  condition:
    - condition: state
      entity_id: input_boolean.auto_cooling
      state: "on"
  action:
    - service: switch.turn_on
      target:
        entity_id: switch.porch_fan
    - service: input_select.select_option
      target:
        entity_id: input_select.climate_mode
      data:
        option: cooling

- id: morning_wake_denver
  alias: 07:30 Local (America/Denver DST) Morning Fan Off
  trigger:
    - platform: time
      at: "07:30:00"
  action:
    - service: switch.turn_off
      target:
        entity_id: switch.porch_fan
    - service: input_number.increment
      target:
        entity_id: input_number.daily_cycles
`,
  "motion-lamp": `# Motion Sensor -> Hall Lamp (guarded by darkness sensor)
- id: motion_hall_lamp
  alias: Motion turns on hall lamp
  trigger:
    - platform: state
      entity_id: binary_sensor.hall_motion
      to: "on"
  condition:
    - condition: state
      entity_id: binary_sensor.is_dark
      state: "on"
  action:
    - service: switch.turn_on
      data:
        entity_id: switch.hall_lamp
    - service: mqtt.publish
      data:
        topic: home/hall/log
        payload: "motion_lamp_on"
`,
  "greenhouse": `# Lean-To Greenhouse Standalone MCU Controller (4.5 KB SRAM / 1,138 B ROM)
# Heater < 45F (door closed) / off > 52F | Vent > 78F / off < 72F
# Door open >= 2m cuts heater | Freeze alarm < 36F / clears > 40F
- id: gh_heater_on
  alias: Greenhouse Heater On
  trigger:
    - platform: numeric_state
      entity_id: sensor.greenhouse_temp
      below: 45
  condition:
    - condition: state
      entity_id: binary_sensor.gh_door
      state: "off"
  action:
    - service: switch.turn_off
      target:
        entity_id: switch.gh_vent_fan
    - service: switch.turn_on
      target:
        entity_id: switch.gh_heater

- id: gh_heater_off
  alias: Greenhouse Heater Off
  trigger:
    - platform: numeric_state
      entity_id: sensor.greenhouse_temp
      above: 52
  action:
    - service: switch.turn_off
      target:
        entity_id: switch.gh_heater

- id: gh_door_cutoff
  alias: Greenhouse Door Open Heater Cutoff
  trigger:
    - platform: state
      entity_id: binary_sensor.gh_door
      to: "on"
      for: "00:02:00"
  action:
    - service: switch.turn_off
      target:
        entity_id: switch.gh_heater

- id: gh_vent_on
  alias: Greenhouse Vent Fan On
  trigger:
    - platform: numeric_state
      entity_id: sensor.greenhouse_temp
      above: 78
  action:
    - service: switch.turn_off
      target:
        entity_id: switch.gh_heater
    - service: switch.turn_on
      target:
        entity_id: switch.gh_vent_fan

- id: gh_vent_off
  alias: Greenhouse Vent Fan Off
  trigger:
    - platform: numeric_state
      entity_id: sensor.greenhouse_temp
      below: 72
  action:
    - service: switch.turn_off
      target:
        entity_id: switch.gh_vent_fan

- id: gh_freeze_on
  alias: Greenhouse Freeze Alarm On
  trigger:
    - platform: numeric_state
      entity_id: sensor.greenhouse_temp
      below: 36
  action:
    - service: switch.turn_on
      target:
        entity_id: switch.gh_freeze_alarm

- id: gh_freeze_off
  alias: Greenhouse Freeze Alarm Clear
  trigger:
    - platform: numeric_state
      entity_id: sensor.greenhouse_temp
      above: 40
  action:
    - service: switch.turn_off
      target:
        entity_id: switch.gh_freeze_alarm
`,
  "overheat-fan": `# Porch Overheat Fan (numeric_state hysteresis thresholds)
- id: porch_fan_on
  alias: Start porch fan above 30C
  trigger:
    - platform: numeric_state
      entity_id: sensor.porch_temp
      above: 30
  action:
    - service: switch.turn_on
      data:
        entity_id: switch.porch_fan
    - service: mqtt.publish
      data:
        topic: home/porch/alert
        payload: "overheat_fan_on"

- id: porch_fan_off
  alias: Stop porch fan below 26C
  trigger:
    - platform: numeric_state
      entity_id: sensor.porch_temp
      below: 26
  action:
    - service: switch.turn_off
      data:
        entity_id: switch.porch_fan
    - service: mqtt.publish
      data:
        topic: home/porch/alert
        payload: "cooled_fan_off"
`,
  "auto-off-restart": `# 5-Min Auto-Off Delay (mode: restart)
# Trigger motion ON -> lamp turns ON + Forth task yields for 5m.
# Re-trigger motion ON before 5m -> previous task cancelled & restarted!
- id: motion_auto_off
  alias: Hall lamp 5-min auto-off
  mode: restart
  trigger:
    - platform: state
      entity_id: binary_sensor.hall_motion
      to: "on"
  action:
    - service: switch.turn_on
      data:
        entity_id: switch.hall_ceiling
    - delay: "00:05:00"
    - service: switch.turn_off
      data:
        entity_id: switch.hall_ceiling
    - service: mqtt.publish
      data:
        topic: home/hall/timer
        payload: "auto_off_elapsed"
`,
  "choose-night-mode": `# Branching Choose / Night Mode (event trigger + choose/default + repeat)
- id: doorbell_router
  alias: Doorbell night vs day routing
  trigger:
    - platform: event
      event_type: doorbell_pressed
  action:
    - choose:
        - conditions:
            - condition: state
              entity_id: binary_sensor.night_mode
              state: "on"
          sequence:
            - service: switch.turn_on
              data:
                entity_id: switch.porch_dim
            - service: mqtt.publish
              data:
                topic: home/doorbell/mode
                payload: "silent_night_alert"
      default:
        - repeat:
            count: 2
            sequence:
              - service: mqtt.publish
                data:
                  topic: home/doorbell/chime
                  payload: "ding_dong"
        - service: switch.turn_on
          data:
            entity_id: switch.entry_bright
`,
};

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8");

let wasm = null;
let lastCompile = null;
let lastRomBytes = null;
let lastSnapshot = null;
let debounceTimer = null;

// ---- Safe DOM Helpers ----
function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = String(text);
  return node;
}

function clearNode(node) {
  while (node.firstChild) node.removeChild(node.firstChild);
}

// ---- WASM ABI Bridge ----
async function initWasm() {
  const wasmUrl = "./marge_forth_studio.wasm";
  let instance;
  if (typeof WebAssembly.instantiateStreaming === "function") {
    try {
      const resp = await fetch(wasmUrl);
      if (!resp.ok) throw new Error(`HTTP ${resp.status} loading ${wasmUrl}`);
      const res = await WebAssembly.instantiateStreaming(resp, {});
      instance = res.instance;
    } catch (_) {
      const resp = await fetch(wasmUrl);
      if (!resp.ok) throw new Error(`HTTP ${resp.status} loading ${wasmUrl}`);
      const buf = await resp.arrayBuffer();
      const res = await WebAssembly.instantiate(buf, {});
      instance = res.instance;
    }
  } else {
    const resp = await fetch(wasmUrl);
    if (!resp.ok) throw new Error(`HTTP ${resp.status} loading ${wasmUrl}`);
    const buf = await resp.arrayBuffer();
    const res = await WebAssembly.instantiate(buf, {});
    instance = res.instance;
  }
  wasm = instance.exports;
}

function readResultJson() {
  const ptr = wasm.wasm_result_ptr();
  const len = wasm.wasm_result_len();
  const view = new Uint8Array(wasm.memory.buffer, ptr, len);
  const text = decoder.decode(view);
  return JSON.parse(text);
}

function allocAndWrite(bytes) {
  const ptr = wasm.wasm_alloc(bytes.length);
  if (bytes.length > 0) {
    new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
  }
  return ptr;
}

const BUNDLE_EXTRAS = {
  "split-smart-home": {
    tz: "America/Denver",
    devices: JSON.stringify(
      [
        {
          topic: "homeassistant/sensor/porch_temp/config",
          payload: {
            "~": "home/porch",
            name: "Porch Temp",
            stat_t: "~/telemetry",
            val_tpl: "{{ value_json.temp_c | float }}",
            avty_t: "~/status",
            unit_of_meas: "°C",
            dev_cla: "temperature",
          },
        },
        {
          topic: "homeassistant/switch/porch_fan/config",
          payload: {
            "~": "home/porch/fan",
            name: "Porch Fan",
            stat_t: "~/state",
            cmd_t: "~/set",
            pl_on: "ON",
            pl_off: "OFF",
            ret: true,
          },
        },
      ],
      null,
      2
    ),
    helpers: `input_boolean:
  auto_cooling:
    name: Auto Cooling
    initial: true

input_number:
  daily_cycles:
    name: Daily Cycles
    min: 0
    max: 100
    initial: 0
    step: 1

input_select:
  climate_mode:
    name: Climate Mode
    options:
      - idle
      - cooling
      - heating
    initial: idle
`,
  },
  greenhouse: {
    tz: "America/Denver",
    devices: JSON.stringify(
      [
        {
          topic: "homeassistant/sensor/greenhouse_temp/config",
          payload: {
            "~": "greenhouse/gh1",
            name: "Greenhouse Temp",
            stat_t: "~/temp",
            unit_of_meas: "°F",
            dev_cla: "temperature",
          },
        },
        {
          topic: "homeassistant/switch/gh_heater/config",
          payload: {
            "~": "greenhouse/gh1/heater",
            name: "GH Heater",
            stat_t: "~/state",
            cmd_t: "~/set",
          },
        },
      ],
      null,
      2
    ),
    helpers: "",
  },
};

const configState = {
  activeTab: "automations",
  automations: "",
  devices: "",
  helpers: "",
  tz: "",
};

function splitHelpersYaml(text) {
  const out = {
    input_boolean: [],
    input_number: [],
    input_select: [],
    input_text: [],
    input_datetime: [],
  };
  let cur = null;
  for (const line of (text || "").split("\n")) {
    const m = line.match(/^(input_(?:boolean|number|select|text|datetime))\s*:\s*$/);
    if (m) {
      cur = m[1];
      continue;
    }
    if (cur) {
      if (line.startsWith("  ")) {
        out[cur].push(line.slice(2));
      } else if (line.trim() === "" || line.trim().startsWith("#")) {
        out[cur].push(line);
      } else {
        cur = null;
      }
    }
  }
  return {
    input_boolean_yaml: out.input_boolean.join("\n"),
    input_number_yaml: out.input_number.join("\n"),
    input_select_yaml: out.input_select.join("\n"),
    input_text_yaml: out.input_text.join("\n"),
    input_datetime_yaml: out.input_datetime.join("\n"),
  };
}

function wasmCompileYaml(yamlText) {
  const bytes = encoder.encode(yamlText);
  const ptr = allocAndWrite(bytes);
  try {
    const rc = wasm.wasm_compile_yaml(ptr, bytes.length);
    return { rc, data: readResultJson() };
  } finally {
    wasm.wasm_free(ptr, bytes.length);
  }
}

function wasmCompileBundle(reqObj) {
  const bytes = encoder.encode(JSON.stringify(reqObj));
  const ptr = allocAndWrite(bytes);
  try {
    const rc = wasm.wasm_compile_bundle(ptr, bytes.length);
    return { rc, data: readResultJson() };
  } finally {
    wasm.wasm_free(ptr, bytes.length);
  }
}

function wasmVmLoad(romBytes) {
  const ptr = allocAndWrite(romBytes);
  try {
    const rc = wasm.wasm_vm_load(ptr, romBytes.length);
    return { rc, data: readResultJson() };
  } finally {
    wasm.wasm_free(ptr, romBytes.length);
  }
}

function wasmVmSetState(entityId, stateStr, seedOnly = false) {
  const eb = encoder.encode(entityId);
  const sb = encoder.encode(String(stateStr));
  const ep = allocAndWrite(eb);
  const sp = allocAndWrite(sb);
  try {
    const fn = seedOnly ? wasm.wasm_vm_seed_state : wasm.wasm_vm_set_state;
    const rc = fn(ep, eb.length, sp, sb.length);
    return { rc, data: readResultJson() };
  } finally {
    wasm.wasm_free(ep, eb.length);
    wasm.wasm_free(sp, sb.length);
  }
}

function wasmVmFireEvent(eventType) {
  const eb = encoder.encode(eventType);
  const ep = allocAndWrite(eb);
  try {
    const rc = wasm.wasm_vm_fire_event(ep, eb.length);
    return { rc, data: readResultJson() };
  } finally {
    wasm.wasm_free(ep, eb.length);
  }
}

function wasmVmAdvanceMs(ms) {
  const rc = wasm.wasm_vm_advance_ms(ms >>> 0);
  return { rc, data: readResultJson() };
}

function decodeBase64ToBytes(b64) {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return bytes;
}

// ---- Formatting Helpers ----
function formatClock(ms) {
  const totalSec = Math.floor(ms / 1000);
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  const remMs = ms % 1000;
  return `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}.${String(remMs).padStart(3, "0")}`;
}

function formatDurationShort(ms) {
  if (ms >= 60000) {
    const m = Math.floor(ms / 60000);
    const s = Math.floor((ms % 60000) / 1000);
    return s > 0 ? `${m}m ${s}s` : `${m}m`;
  }
  if (ms >= 1000) {
    return `${(ms / 1000).toFixed(ms % 1000 === 0 ? 0 : 1)}s`;
  }
  return `${ms}ms`;
}

// ---- UI Elements ----
const dom = {
  presetSelect: document.getElementById("preset-select"),
  tzSelect: document.getElementById("tz-select"),
  cfgTabs: document.querySelectorAll(".cfg-tab"),
  compileBadge: document.getElementById("compile-badge"),
  btnDownload: document.getElementById("btn-download-mfb"),
  btnResetPreset: document.getElementById("btn-reset-preset"),
  btnCopyFth: document.getElementById("btn-copy-fth"),
  btnResetVm: document.getElementById("btn-reset-vm"),
  btnPushRom: document.getElementById("btn-push-rom"),
  pushUrl: document.getElementById("push-url"),
  pushToken: document.getElementById("push-token"),
  pushStatus: document.getElementById("push-status"),
  compileMs: document.getElementById("compile-ms"),
  editorGutter: document.getElementById("editor-gutter"),
  yamlEditor: document.getElementById("yaml-editor"),
  compileError: document.getElementById("compile-error"),
  compileWarnings: document.getElementById("compile-warnings"),
  statAutos: document.getElementById("stat-autos"),
  statTriggers: document.getElementById("stat-triggers"),
  statDevices: document.getElementById("stat-devices"),
  statHelpers: document.getElementById("stat-helpers"),
  statDst: document.getElementById("stat-dst"),
  statStrings: document.getElementById("stat-strings"),
  statCodeBytes: document.getElementById("stat-code-bytes"),
  romTotalPill: document.getElementById("rom-total-pill"),
  romCrcPill: document.getElementById("rom-crc-pill"),
  romRatioLabel: document.getElementById("rom-ratio-label"),
  romBar: document.getElementById("rom-bar"),
  romLegend: document.getElementById("rom-legend"),
  fthLinesCount: document.getElementById("fth-lines-count"),
  fthListing: document.getElementById("fth-listing"),
  hexdumpSize: document.getElementById("hexdump-size"),
  hexdumpBody: document.getElementById("hexdump-body"),
  vmClock: document.getElementById("vm-clock"),
  teleOps: document.getElementById("tele-ops"),
  teleStack: document.getElementById("tele-stack"),
  teleMqtt: document.getElementById("tele-mqtt"),
  entityCount: document.getElementById("entity-count"),
  entityControls: document.getElementById("entity-controls"),
  taskCount: document.getElementById("task-count"),
  activeTasks: document.getElementById("active-tasks"),
  traceCount: document.getElementById("trace-count"),
  traceList: document.getElementById("trace-list"),
};

// ---- Editor Gutter ----
function updateGutter() {
  const lines = dom.yamlEditor.value.split("\n").length;
  let buf = "";
  for (let i = 1; i <= lines; i++) {
    buf += i === 1 ? "1" : `\n${i}`;
  }
  dom.editorGutter.textContent = buf;
}

// ---- Render ROM Anatomy & Hex Dump ----
function renderRomAnatomy(compiled) {
  clearNode(dom.romBar);
  clearNode(dom.romLegend);

  const total = compiled.rom_total_bytes || 1;
  dom.romTotalPill.textContent = `${compiled.rom_total_bytes} B`;
  if (dom.romCrcPill && compiled.crc32) {
    dom.romCrcPill.textContent = `crc32: 0x${compiled.crc32}`;
  }
  if (dom.romRatioLabel) {
    const inBytes = compiled.config_input_bytes || 0;
    if (inBytes > 0) {
      dom.romRatioLabel.textContent = `Config ${inBytes} B -> Runtime ${compiled.rom_total_bytes} B (0 YAML on device)`;
    } else {
      dom.romRatioLabel.textContent = "Header · Strings · Autos · Triggers · Code · CFG2";
    }
  }

  const segments = [
    { key: "hdr", label: "Header", bytes: compiled.header_bytes, cls: "seg-hdr" },
    { key: "str", label: "Strings", bytes: compiled.string_pool_bytes, cls: "seg-str" },
    { key: "auto", label: "Autos", bytes: compiled.autos_bytes, cls: "seg-auto" },
    { key: "trig", label: "Triggers", bytes: compiled.triggers_bytes, cls: "seg-trig" },
    { key: "code", label: "Bytecode", bytes: compiled.code_bytes, cls: "seg-code" },
    { key: "cfg2", label: "CFG2", bytes: compiled.cfg2_bytes || 0, cls: "seg-cfg2" },
  ];

  for (const seg of segments) {
    if (seg.bytes <= 0) continue;
    const pct = (seg.bytes / total) * 100;
    const barSeg = el("div", `rom-seg ${seg.cls}`, pct >= 11 ? `${seg.bytes}B` : "");
    barSeg.style.width = `${pct.toFixed(2)}%`;
    barSeg.title = `${seg.label}: ${seg.bytes} bytes (${pct.toFixed(1)}%)`;
    dom.romBar.appendChild(barSeg);
  }

  for (const seg of segments) {
    if (seg.key === "cfg2" && seg.bytes <= 0) continue;
    const item = el("span", "rom-legend-item");
    item.appendChild(el("span", `swatch ${seg.cls}`));
    item.appendChild(document.createTextNode(`${seg.label} ${seg.bytes}B`));
    dom.romLegend.appendChild(item);
  }
}

function renderForthListing(listing) {
  clearNode(dom.fthListing);
  const lines = (listing || "").replace(/\n$/, "").split("\n");
  dom.fthLinesCount.textContent = `${lines.length} lines`;

  const opWords = new Set([
    "STATE=", "NUM-IN-RANGE?", "SVC-CALL", "SVC-CALL-ARG", "MQTT-PUB", "MS-DELAY",
    "ASSERT-COND", "AND", "OR", "0=", "IF", "ELSE", "THEN", "BEGIN", "UNTIL", "DROP",
  ]);

  for (const line of lines) {
    const trimmed = line.trim();
    const row = el("span", "fth-line");
    if (trimmed.startsWith("\\")) {
      row.classList.add("fth-comment");
      row.textContent = line;
    } else if (trimmed.startsWith(":") || trimmed.startsWith(";")) {
      row.classList.add("fth-def");
      row.textContent = line;
    } else {
      // Tokenize S" ..." literals and Forth words safely with DOM nodes.
      let idx = 0;
      while (idx < line.length) {
        const sStart = line.indexOf('S" ', idx);
        if (sStart !== -1) {
          if (sStart > idx) {
            appendForthText(row, line.slice(idx, sStart), opWords);
          }
          const sEnd = line.indexOf('"', sStart + 3);
          if (sEnd !== -1) {
            row.appendChild(el("span", "fth-str", line.slice(sStart, sEnd + 1)));
            idx = sEnd + 1;
            continue;
          }
        }
        appendForthText(row, line.slice(idx), opWords);
        break;
      }
    }
    dom.fthListing.appendChild(row);
  }
}

function appendForthText(parent, chunk, opWords) {
  const parts = chunk.split(/(\s+)/);
  for (const part of parts) {
    if (!part) continue;
    if (opWords.has(part)) {
      parent.appendChild(el("span", "fth-op", part));
    } else if (part.startsWith("\\")) {
      parent.appendChild(el("span", "fth-comment", part));
    } else {
      parent.appendChild(document.createTextNode(part));
    }
  }
}

function renderHexDump(romBytes, compiled) {
  clearNode(dom.hexdumpBody);
  dom.hexdumpSize.textContent = `${romBytes.length} bytes`;

  const offStr = compiled.header_bytes;
  const offAuto = offStr + compiled.string_pool_bytes;
  const offTrig = offAuto + compiled.autos_bytes;
  const offCode = offTrig + compiled.triggers_bytes;
  const offCfg2 = offCode + compiled.code_bytes;

  function byteClass(pos) {
    if (pos < offStr) return "hex-b-hdr";
    if (pos < offAuto) return "hex-b-str";
    if (pos < offTrig) return "hex-b-auto";
    if (pos < offCode) return "hex-b-trig";
    if (pos < offCfg2) return "hex-b-code";
    return "hex-b-cfg2";
  }

  for (let rowOff = 0; rowOff < romBytes.length; rowOff += 16) {
    const row = el("div", "hex-row");
    row.appendChild(el("span", "hex-off", `${rowOff.toString(16).padStart(4, "0")}:`));

    const hexSpan = el("span", "hex-bytes");
    let ascii = "";
    for (let i = 0; i < 16; i++) {
      const pos = rowOff + i;
      if (pos < romBytes.length) {
        const b = romBytes[pos];
        hexSpan.appendChild(el("span", byteClass(pos), b.toString(16).padStart(2, "0")));
        ascii += b >= 32 && b <= 126 ? String.fromCharCode(b) : ".";
      } else {
        hexSpan.appendChild(el("span", "hex-off", "  "));
        ascii += " ";
      }
    }
    row.appendChild(hexSpan);
    row.appendChild(el("span", "hex-ascii", `|${ascii}|`));
    dom.hexdumpBody.appendChild(row);
  }
}

// ---- Render Live VM Simulator ----
function renderVmSnapshot(snapshot) {
  lastSnapshot = snapshot;
  if (!snapshot) return;

  dom.vmClock.textContent = formatClock(snapshot.now_ms || 0);
  dom.teleOps.textContent = String(snapshot.ops_executed || 0);
  dom.teleStack.textContent = `${snapshot.stack_high_water || 0} / 32`;
  dom.teleMqtt.textContent = String(snapshot.mqtt_published || 0);

  renderEntityControls(snapshot);
  renderActiveTasks(snapshot);
  renderTrace(snapshot);
}

function renderEntityControls(snapshot) {
  clearNode(dom.entityControls);
  const discovered = (lastCompile && lastCompile.entities) || [];
  const events = (lastCompile && lastCompile.events) || [];
  const liveEntities = snapshot.entities || {};

  dom.entityCount.textContent = `${discovered.length} entities · ${events.length} events`;

  if (discovered.length === 0 && events.length === 0) {
    dom.entityControls.appendChild(
      el("div", "empty-note", "No entities or events discovered in YAML yet.")
    );
    return;
  }

  // Event trigger buttons
  if (events.length > 0) {
    const evRow = el("div", "ent-row");
    const evTop = el("div", "ent-top");
    evTop.appendChild(el("span", "ent-id", "Event Bus Triggers"));
    evTop.appendChild(el("span", "ent-role", "platform: event"));
    evRow.appendChild(evTop);

    const btnWrap = el("div", "ent-ctrl-row");
    for (const evType of events) {
      const btn = el("button", "event-btn", `Fire "${evType}"`);
      btn.type = "button";
      btn.addEventListener("click", () => {
        const res = wasmVmFireEvent(evType);
        if (res.rc === 0) renderVmSnapshot(res.data);
      });
      btnWrap.appendChild(btn);
    }
    evRow.appendChild(btnWrap);
    dom.entityControls.appendChild(evRow);
  }

  // Virtual entities
  for (const spec of discovered) {
    const current = liveEntities[spec.entity_id] ?? spec.default_state;
    const isOn = current === "on";
    const row = el("div", isOn ? "ent-row state-on" : "ent-row");

    const top = el("div", "ent-top");
    top.appendChild(el("span", "ent-id", spec.entity_id));

    const meta = el("div", "ent-meta");
    meta.appendChild(el("span", "ent-role", (spec.roles || []).join("/")));
    meta.appendChild(
      el("span", isOn ? "ent-state-pill is-on" : "ent-state-pill", current)
    );
    top.appendChild(meta);
    row.appendChild(top);

    const ctrl = el("div", "ent-ctrl-row");
    if (spec.kind === "binary" || spec.kind === "switch") {
      for (const st of ["off", "on"]) {
        const btn = el("button", current === st ? "toggle-btn active" : "toggle-btn", st.toUpperCase());
        btn.type = "button";
        btn.addEventListener("click", () => {
          const res = wasmVmSetState(spec.entity_id, st, false);
          if (res.rc === 0) renderVmSnapshot(res.data);
        });
        ctrl.appendChild(btn);
      }
      // Also render any extra non-on/off states mentioned in YAML
      for (const extra of spec.suggested_states || []) {
        if (extra === "on" || extra === "off") continue;
        const btn = el("button", current === extra ? "toggle-btn active" : "toggle-btn", extra);
        btn.type = "button";
        btn.addEventListener("click", () => {
          const res = wasmVmSetState(spec.entity_id, extra, false);
          if (res.rc === 0) renderVmSnapshot(res.data);
        });
        ctrl.appendChild(btn);
      }
    } else if (spec.kind === "numeric") {
      const minV = Number.isFinite(spec.min) ? spec.min : 0;
      const maxV = Number.isFinite(spec.max) ? spec.max : 100;
      const numVal = Number.isFinite(Number(current)) ? Number(current) : minV;

      const slider = el("input", "num-slider");
      slider.type = "range";
      slider.min = String(minV);
      slider.max = String(maxV);
      slider.step = "0.5";
      slider.value = String(numVal);

      const numIn = el("input", "num-input");
      numIn.type = "number";
      numIn.step = "0.5";
      numIn.value = String(numVal);

      const commitNumeric = (valStr) => {
        const res = wasmVmSetState(spec.entity_id, valStr, false);
        if (res.rc === 0) renderVmSnapshot(res.data);
      };

      slider.addEventListener("input", () => {
        numIn.value = slider.value;
      });
      slider.addEventListener("change", () => commitNumeric(slider.value));
      numIn.addEventListener("change", () => commitNumeric(numIn.value));

      ctrl.appendChild(slider);
      ctrl.appendChild(numIn);

      if (spec.thresholds && spec.thresholds.length > 0) {
        const thText = spec.thresholds.map((t) => `th:${t}`).join(" ");
        ctrl.appendChild(el("span", "ent-role", thText));
      }
    } else {
      for (const st of spec.suggested_states || []) {
        const btn = el("button", current === st ? "toggle-btn active" : "toggle-btn", st);
        btn.type = "button";
        btn.addEventListener("click", () => {
          const res = wasmVmSetState(spec.entity_id, st, false);
          if (res.rc === 0) renderVmSnapshot(res.data);
        });
        ctrl.appendChild(btn);
      }
      const txt = el("input", "state-input");
      txt.type = "text";
      txt.placeholder = "custom state";
      txt.value = current;
      const setBtn = el("button", "toggle-btn", "Set");
      setBtn.type = "button";
      setBtn.addEventListener("click", () => {
        const res = wasmVmSetState(spec.entity_id, txt.value, false);
        if (res.rc === 0) renderVmSnapshot(res.data);
      });
      ctrl.appendChild(txt);
      ctrl.appendChild(setBtn);
    }

    row.appendChild(ctrl);
    dom.entityControls.appendChild(row);
  }
}

function renderActiveTasks(snapshot) {
  clearNode(dom.activeTasks);
  const tasks = snapshot.tasks || [];
  const holds = snapshot.hold_timers || [];
  const total = tasks.length + holds.length;
  dom.taskCount.textContent = `${total} active`;

  if (total === 0) {
    dom.activeTasks.appendChild(
      el("div", "empty-note", "Idle — no sleeping Forth tasks or hold timers.")
    );
    return;
  }

  for (const t of tasks) {
    const row = el("div", "task-row");
    const top = el("div", "task-top");
    top.appendChild(
      el("span", "", `Task #${t.id} · auto #${t.auto_idx} (${t.alias})`)
    );
    const pcHex = `0x${Number(t.pc).toString(16).padStart(4, "0")}`;
    top.appendChild(
      el(
        "span",
        "c-trig",
        `PC ${pcHex} · wake in ${formatDurationShort(t.remaining_ms)}`
      )
    );
    row.appendChild(top);

    if (t.delay_total_ms > 0) {
      const elapsed = Math.max(0, t.delay_total_ms - t.remaining_ms);
      const pct = Math.min(100, (elapsed / t.delay_total_ms) * 100);
      const track = el("div", "task-bar-track");
      const fill = el("div", "task-bar-fill");
      fill.style.width = `${pct.toFixed(1)}%`;
      track.appendChild(fill);
      row.appendChild(track);
    }
    dom.activeTasks.appendChild(row);
  }

  for (const h of holds) {
    const row = el("div", "task-row");
    const top = el("div", "task-top");
    top.appendChild(el("span", "", `Hold Timer · ${h.entity_id} -> auto #${h.auto_idx}`));
    top.appendChild(
      el("span", "c-trig", `fires in ${formatDurationShort(h.remaining_ms)}`)
    );
    row.appendChild(top);
    dom.activeTasks.appendChild(row);
  }
}

function renderTrace(snapshot) {
  clearNode(dom.traceList);
  const trace = snapshot.trace || [];
  dom.traceCount.textContent = `${trace.length} events`;

  if (trace.length === 0) {
    dom.traceList.appendChild(el("div", "empty-note", "No execution trace yet."));
    return;
  }

  // Render newest first so live interactions appear immediately at the top.
  for (let i = trace.length - 1; i >= 0; i--) {
    const tr = trace[i];
    const row = el("div", `trace-row kind-${tr.kind}`);
    row.appendChild(el("span", "tr-time", formatClock(tr.time_ms)));
    row.appendChild(
      el(
        "span",
        "tr-pc",
        tr.pc !== null && tr.pc !== undefined
          ? `0x${Number(tr.pc).toString(16).padStart(4, "0")}`
          : "----"
      )
    );
    row.appendChild(el("span", "tr-op", tr.op));
    row.appendChild(el("span", "tr-detail", tr.detail));
    const stackStr =
      tr.stack && tr.stack.length > 0 ? `[${tr.stack.join(", ")}]` : "[]";
    row.appendChild(el("span", "tr-stack", stackStr));
    dom.traceList.appendChild(row);
  }
}

// ---- Compile + Load VM Pipeline ----
function seedAndLoadVm(romBytes, compiled) {
  const loadRes = wasmVmLoad(romBytes);
  if (loadRes.rc !== 0) {
    return;
  }
  let snap = loadRes.data;
  for (const ent of compiled.entities || []) {
    const seedRes = wasmVmSetState(ent.entity_id, ent.default_state, true);
    if (seedRes.rc === 0) snap = seedRes.data;
  }
  renderVmSnapshot(snap);
}

function syncActiveTabToState() {
  configState[configState.activeTab] = dom.yamlEditor.value;
}

function setActiveTab(tab) {
  syncActiveTabToState();
  configState.activeTab = tab;
  dom.cfgTabs.forEach((btn) => {
    const isAct = btn.getAttribute("data-tab") === tab;
    btn.classList.toggle("active", isAct);
    btn.setAttribute("aria-selected", isAct ? "true" : "false");
  });
  dom.yamlEditor.value = configState[tab] || "";
  updateGutter();
}

function loadPreset(key) {
  if (!PRESETS[key]) return;
  const extra = BUNDLE_EXTRAS[key] || { devices: "", helpers: "", tz: "" };
  configState.automations = PRESETS[key];
  configState.devices = extra.devices || "";
  configState.helpers = extra.helpers || "";
  configState.tz = extra.tz || "";
  if (dom.tzSelect) dom.tzSelect.value = configState.tz;
  dom.yamlEditor.value = configState[configState.activeTab] || "";
  updateGutter();
}

function runCompile() {
  if (!wasm) return;
  syncActiveTabToState();
  const t0 = performance.now();
  const useBundle = typeof wasm.wasm_compile_bundle === "function";
  let res;
  if (useBundle) {
    const hSplit = splitHelpersYaml(configState.helpers);
    res = wasmCompileBundle({
      automations_yaml: configState.automations,
      devices_json: configState.devices,
      tz: configState.tz,
      ...hSplit,
    });
  } else {
    res = wasmCompileYaml(configState.automations);
  }
  const { rc, data } = res;
  const dt = performance.now() - t0;
  dom.compileMs.textContent = `${dt.toFixed(1)} ms`;

  if (rc !== 0 || data.error) {
    dom.compileBadge.className = "status-badge err tabular";
    dom.compileBadge.textContent = "COMPILE ERR";
    dom.compileError.textContent = data.error || "Compilation failed";
    dom.compileError.classList.remove("hidden");
    dom.compileWarnings.classList.add("hidden");
    dom.btnDownload.disabled = true;
    if (dom.btnPushRom) dom.btnPushRom.disabled = true;
    return;
  }

  dom.compileError.classList.add("hidden");
  const label = data.cfg2_bytes > 0 ? "MFB1+CFG2" : "MFB1";
  if (data.warnings && data.warnings.length > 0) {
    dom.compileWarnings.textContent = `Warnings:\n${data.warnings.map((w) => `- ${w}`).join("\n")}`;
    dom.compileWarnings.classList.remove("hidden");
    dom.compileBadge.className = "status-badge warn tabular";
    dom.compileBadge.textContent = `WASM WARN · ${data.rom_total_bytes} B ${label}`;
  } else {
    dom.compileWarnings.classList.add("hidden");
    dom.compileBadge.className = "status-badge ok tabular";
    dom.compileBadge.textContent = `WASM OK · ${data.rom_total_bytes} B ${label}`;
  }

  lastCompile = data;
  lastRomBytes = decodeBase64ToBytes(data.rom_b64);
  dom.btnDownload.disabled = false;
  if (dom.btnPushRom) dom.btnPushRom.disabled = false;

  dom.statAutos.textContent = String(data.automations);
  dom.statTriggers.textContent = String(data.triggers);
  if (dom.statDevices) dom.statDevices.textContent = String(data.devices || 0);
  if (dom.statHelpers) dom.statHelpers.textContent = String(data.helpers || 0);
  if (dom.statDst) dom.statDst.textContent = String(data.dst_entries || 0);
  dom.statStrings.textContent = String(data.strings);
  dom.statCodeBytes.textContent = `${data.code_bytes} B`;

  renderRomAnatomy(data);
  renderForthListing(data.listing);
  renderHexDump(lastRomBytes, data);
  seedAndLoadVm(lastRomBytes, data);
}

function scheduleCompile() {
  if (debounceTimer) clearTimeout(debounceTimer);
  debounceTimer = setTimeout(runCompile, 180);
}

// ---- Download .mfb ROM ----
function downloadMfbRom() {
  if (!lastRomBytes) return;
  const blob = new Blob([lastRomBytes], { type: "application/octet-stream" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `marge-${dom.presetSelect.value || "bundle"}.mfb`;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

// ---- Push .mfb Bundle Directly to Live Runtime-Only Device (POST /api/rom) ----
async function pushMfbToDevice() {
  if (!lastRomBytes || !dom.pushUrl) return;
  const url = dom.pushUrl.value.trim();
  const tok = dom.pushToken ? dom.pushToken.value.trim() : "";
  if (!url) return;
  if (dom.pushStatus) dom.pushStatus.textContent = "Pushing...";
  try {
    const headers = { "Content-Type": "application/octet-stream" };
    if (tok) headers.Authorization = `Bearer ${tok}`;
    const resp = await fetch(url, { method: "POST", headers, body: lastRomBytes });
    const body = await resp.json().catch(() => ({}));
    if (resp.ok && body.ok) {
      if (dom.pushStatus) {
        dom.pushStatus.textContent = `Swapped! ${body.rom_bytes} B (${body.devices} devs, ${body.helpers} helpers, ${body.dst_entries} DST)`;
      }
    } else {
      if (dom.pushStatus) {
        dom.pushStatus.textContent = `HTTP ${resp.status}: ${body.error || body.message || "rejected"}`;
      }
    }
  } catch (err) {
    if (dom.pushStatus) dom.pushStatus.textContent = `Push failed: ${err.message}`;
  }
}

// ---- Event Wiring ----
function bindEvents() {
  dom.yamlEditor.addEventListener("input", () => {
    syncActiveTabToState();
    updateGutter();
    scheduleCompile();
  });

  dom.yamlEditor.addEventListener("scroll", () => {
    dom.editorGutter.scrollTop = dom.yamlEditor.scrollTop;
  });

  dom.cfgTabs.forEach((btn) => {
    btn.addEventListener("click", () => {
      setActiveTab(btn.getAttribute("data-tab"));
    });
  });

  if (dom.tzSelect) {
    dom.tzSelect.addEventListener("change", () => {
      configState.tz = dom.tzSelect.value;
      runCompile();
    });
  }

  // Insert 2 spaces on Tab inside the editor
  dom.yamlEditor.addEventListener("keydown", (e) => {
    if (e.key === "Tab") {
      e.preventDefault();
      const start = dom.yamlEditor.selectionStart;
      const end = dom.yamlEditor.selectionEnd;
      const val = dom.yamlEditor.value;
      dom.yamlEditor.value = `${val.slice(0, start)}  ${val.slice(end)}`;
      dom.yamlEditor.selectionStart = dom.yamlEditor.selectionEnd = start + 2;
      syncActiveTabToState();
      updateGutter();
      scheduleCompile();
    }
  });

  dom.presetSelect.addEventListener("change", () => {
    loadPreset(dom.presetSelect.value);
    runCompile();
  });

  dom.btnResetPreset.addEventListener("click", () => {
    loadPreset(dom.presetSelect.value);
    runCompile();
  });

  dom.btnDownload.addEventListener("click", downloadMfbRom);
  if (dom.btnPushRom) dom.btnPushRom.addEventListener("click", pushMfbToDevice);

  dom.btnCopyFth.addEventListener("click", async () => {
    if (!lastCompile || !lastCompile.listing) return;
    try {
      await navigator.clipboard.writeText(lastCompile.listing);
      dom.btnCopyFth.textContent = "Copied!";
      setTimeout(() => {
        dom.btnCopyFth.textContent = "Copy .fth";
      }, 1200);
    } catch (_) {
      dom.btnCopyFth.textContent = "Copy failed";
      setTimeout(() => {
        dom.btnCopyFth.textContent = "Copy .fth";
      }, 1200);
    }
  });

  dom.btnResetVm.addEventListener("click", () => {
    if (lastRomBytes && lastCompile) {
      seedAndLoadVm(lastRomBytes, lastCompile);
    }
  });

  document.querySelectorAll(".btn-time").forEach((btn) => {
    btn.addEventListener("click", () => {
      if (!wasm) return;
      const ms = Number(btn.getAttribute("data-advance")) || 0;
      const res = wasmVmAdvanceMs(ms);
      if (res.rc === 0) renderVmSnapshot(res.data);
    });
  });
}

// ---- Boot ----
async function main() {
  bindEvents();
  dom.presetSelect.value = "split-smart-home";
  loadPreset("split-smart-home");

  try {
    await initWasm();
    runCompile();
  } catch (err) {
    dom.compileBadge.className = "status-badge err";
    dom.compileBadge.textContent = "WASM LOAD FAILED";
    dom.compileError.textContent = `Could not load marge_forth_studio.wasm: ${err.message}\nServe docs/ over HTTP (e.g. python3 -m http.server -d docs 8080) or GitHub Pages.`;
    dom.compileError.classList.remove("hidden");
  }
}

main();
