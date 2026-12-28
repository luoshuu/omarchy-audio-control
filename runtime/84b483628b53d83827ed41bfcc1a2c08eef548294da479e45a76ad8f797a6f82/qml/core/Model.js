const RE_SEP_G = /[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u2028-\u202e\u2066-\u2069\ufeff\s]+/g
const RE_STRICT_MAC = /^(?:[0-9a-f]{12}|(?:[0-9a-f]{2}[:_-]){5}[0-9a-f]{2})$/i
const RE_UPPER = /[A-Z]/g
const RE_GROUP_SINK = /^omarchy_audio_group_[0-9a-f]{16}$/
const RE_DESKTOP = /\.desktop$/i
const RE_FRIENDLY = /^(?:sof-soundwire|built-?in audio)\s|\s(?:Output|Input)$|\bMicrophones\b/i
const RE_INTERNAL = /^(?:quickshell(?:-peak-monitor)?$|omarchy_audio_test|omarchy_speaker_tuning|(?:output\.)?omarchy_audio_group_)/
const RE_HEADPHONES = /headphone|headset|earbud|earphone|airpod/
const EMPTY_PROPS = Object.freeze({})
const TABS = { devices: 0, bluetooth: 1, policy: 2, scenes: 3, routing: 4, diagnostics: 5 }
const KNOWN_STREAMS = { spotify: "Spotify" }
const ICON_ALIASES = { "chromium-browser": "chromium", "spotify-client": "spotify", discord: "discord" }
const LABEL_ICONS = { spotify: "spotify", chromium: "chromium" }
const VOLUME_BANDS = [
  [126, "level.overdrive", "Overdrive"], [100, "level.concertHall", "Concert hall"],
  [85, "level.partyMode", "Party mode"], [70, "level.crankedUp", "Cranked up"],
  [50, "level.steadyGroove", "Steady groove"], [30, "level.easyListening", "Easy listening"],
  [15, "level.murmur", "Murmur"], [1, "level.whisper", "Whisper"]
]
function trText(tr, key, fallback) {
  if (!tr) return fallback
  if (typeof tr === "function") return tr(key, fallback)
  return typeof tr.t === "function" ? tr.t(key, fallback) : fallback
}
function trFormat(tr, key, fallback, args) {
  const tmpl = trText(tr, key, fallback)
  return String(tmpl).replace(/%([1-9])/g, (m, i) => {
    const idx = Number(i) - 1
    return idx >= 0 && idx < args.length ? String(args[idx]) : m
  })
}
function trPlural(tr, key, count, oneFallback, otherFallback) {
  const fallback = count === 1 ? oneFallback : otherFallback
  const tmpl = tr && typeof tr === "object" && typeof tr.tn === "function"
    ? tr.tn(key, count, fallback)
    : trText(tr, key, fallback)
  const num = tr && typeof tr === "object" && typeof tr.formatNumber === "function"
    ? tr.formatNumber(count) : String(count)
  return String(tmpl).replace(/%1/g, () => num)
}

const isList = v => !!v && typeof v.length === "number"
const isPlainObject = v => !!v && typeof v === "object" && !Array.isArray(v)
const objOrEmpty = v => isPlainObject(v) ? v : EMPTY_PROPS
const isTrueFlag = v => v === true || v === "true" || v === "1" || v === 1
const hasOwn = (o, k) => !!o && Object.prototype.hasOwnProperty.call(o, String(k))
const mapValue = (o, k, fb) => hasOwn(o, k) ? o[String(k)] : fb
const strictMac = s => RE_STRICT_MAC.test(s) ? s.toLowerCase().replace(/[:_-]/g, "") : ""
const normalizedBluetoothAddress = v => strictMac(String(v || "").trim())
const keysMatch = (a, b) => !!a && !!b && (a === b || a.indexOf(b) !== -1 || b.indexOf(a) !== -1)
const tryOr = (fn, fb) => {
  try { return fn() } catch (_e) { return fb }
}

function nonNegative(v) {
  const n = Number(v)
  return isFinite(n) && n > 0 ? n : 0
}
function clampNumber(v, fb, min, max) {
  const n = Number(v)
  return !isFinite(n) ? fb : (n < min ? min : (n > max ? max : n))
}
function isDigits(text) {
  const len = text.length
  if (len < 1 || len > 20) return false
  for (let i = 0; i < len; i++) {
    const c = text.charCodeAt(i)
    if (c < 48 || c > 57) return false
  }
  return true
}
function digitString(v) {
  if (v === undefined || v === null) return ""
  const t = typeof v === "string" ? v : String(v)
  return isDigits(t) ? t : ""
}
function rawProps(node) {
  try { return node && node.ready && node.properties ? node.properties : EMPTY_PROPS }
  catch (e) { return EMPTY_PROPS }
}
function takeBounded(arr, maxScan, maxOut, fn) {
  const out = []
  if (!isList(arr)) return out
  for (let i = 0, n = Math.min(arr.length, maxScan); i < n && out.length < maxOut; i++) {
    const v = fn(arr[i], i)
    if (v !== undefined) out.push(v)
  }
  return out
}
const readyAudioNodes = list => Array.isArray(list) ? list.filter(n => tryOr(() => !!n && !!n.audio, false)) : []
function utf8Exceeds(text, maxBytes) {
  if (text.length > maxBytes) return true
  if (text.length * 3 <= maxBytes) return false
  let bytes = 0
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i)
    if (c < 0x80) bytes += 1
    else if (c < 0x800) bytes += 2
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < text.length) {
      bytes += 4
      i++
    } else bytes += 3
    if (bytes > maxBytes) return true
  }
  return false
}
function wholeNamePattern(pattern) {
  if (typeof pattern !== "string" || !pattern.length || pattern.length > 256) return null
  try { return new RegExp("^(?:" + pattern + ")$") }
  catch (e) { return null }
}
// Parse /usr/share/omarchy-platform/audio.json hints with bounded size, count, and pattern length.
function parsePlatformAudio(text) {
  const hints = { hidden: [], replaced: [] }
  if (text === undefined || text === null) return hints
  const raw = typeof text === "string" ? text : String(text)
  if (!raw || utf8Exceeds(raw, 65536)) return hints
  let data = null
  try { data = JSON.parse(raw) } catch (e) { return hints }
  if (!isPlainObject(data)) return hints
  if (Array.isArray(data.hidden)) {
    for (let i = 0; i < data.hidden.length && i < 256 && hints.hidden.length < 64; i++) {
      const pattern = wholeNamePattern(data.hidden[i])
      if (pattern) hints.hidden.push(pattern)
    }
  }
  if (Array.isArray(data.replaced)) {
    for (let j = 0; j < data.replaced.length && j < 256 && hints.replaced.length < 64; j++) {
      const entry = data.replaced[j]
      if (!isPlainObject(entry)) continue
      const node = wholeNamePattern(entry.node)
      const by = wholeNamePattern(entry.by)
      if (node && by) hints.replaced.push({ node, by })
    }
  }
  return hints
}
function platformNodeFilter(hints, nodeNames) {
  const hidden = hints && Array.isArray(hints.hidden) ? hints.hidden.slice(0, 64) : []
  const matches = (pattern, value) => pattern && typeof pattern.test === "function" && tryOr(() => pattern.test(value), false)
  const replaced = hints && Array.isArray(hints.replaced) && isList(nodeNames)
    ? hints.replaced.slice(0, 64).filter(r => r && r.node && r.by)
      .map(r => ({ pattern: r.node, by: r.by, first: null, multiple: false })) : []
  if (!hidden.length && !replaced.length) return () => false
  const isReplaced = (r, name) => {
    if (!matches(r.pattern, name)) return false
    if (r.first === null) {
      r.first = ""
      // Only a distinct node can replace the queried name. Two distinct
      // matches suffice, and each rule scans the graph at most once.
      for (let i = 0, limit = Math.min(nodeNames.length, 4096); i < limit; i++) {
        const other = String(nodeNames[i] || "")
        if (!other || other === r.first || !matches(r.by, other)) continue
        if (r.first) {
          r.multiple = true
          break
        }
        r.first = other
      }
    }
    return r.multiple || (r.first !== "" && r.first !== name)
  }
  const byName = Object.create(null)
  return value => {
    const name = String(value || "")
    if (!name) return false
    // The classification and picker fallbacks often query the same node name.
    if (byName[name] === undefined)
      byName[name] = hidden.some(pattern => matches(pattern, name))
        || replaced.some(r => isReplaced(r, name))
    return byName[name]
  }
}
function platformHidesNode(name, hints, nodeNames) {
  return platformNodeFilter(hints, nodeNames)(name)
}
function lookupVirtualInput(node, outputs) {
  if (!node || node.audio || node.isStream === true || node.isSink === true) return null
  const map = outputs && isPlainObject(outputs.virtualInputs) ? outputs.virtualInputs : null
  if (!map) return null
  const id = nodeObjectId(node)
  if (!id) return null
  const entry = mapValue(map, id, null)
  if (!isPlainObject(entry) || entry.known !== true) return null
  if (entry.id !== undefined && String(entry.id) !== id) return null
  const name = nodeName(node)
  const entryName = typeof entry.name === "string" ? entry.name : ""
  if (!name || entryName !== name) return null
  if (node.ready === true) {
    const serial = nodeSerial(node)
    const entrySerial = digitString(entry.serial)
    if (!serial || !entrySerial || serial !== entrySerial) return null
  }
  return entry
}
const virtualInputState = (node, outputs) => tryOr(() =>
  node && node.ready === true ? lookupVirtualInput(node, outputs) : null, null)
const readNodeVolume = (node, outputs) => tryOr(() => {
  if (!node || node.ready !== true) return 0
  if (node.audio) {
    const v = Number(node.audio.volume)
    return isFinite(v) ? v : 0
  }
  const vi = virtualInputState(node, outputs)
  const v = vi ? Number(vi.volume) : 0
  return isFinite(v) && v >= 0 ? v : 0
}, 0)
const readNodeMuted = (node, fb, outputs) => tryOr(() => {
  if (!node || node.ready !== true) return !!fb
  if (node.audio) return node.audio.muted === true
  const vi = virtualInputState(node, outputs)
  return vi ? vi.muted === true : !!fb
}, !!fb)
const nodeStereoBalance = (node, fl, fr, outputs) => tryOr(() => {
  const a = (node && node.audio) || virtualInputState(node, outputs)
  if (!a || !isList(a.volumes)) return { available: false, value: 0 }
  const ch = isList(a.channels) ? a.channels : []
  let l = -1
  let r = -1
  for (let i = 0; i < ch.length && i < 64; i++) {
    if (ch[i] === fl) l = i
    else if (ch[i] === fr) r = i
  }
  if (l >= 0 && r >= 0 && l < a.volumes.length && r < a.volumes.length)
    return { available: true, value: balanceValue(a.volumes[l], a.volumes[r]) }
  return a.volumes.length === 2
    ? { available: true, value: balanceValue(a.volumes[0], a.volumes[1]) }
    : { available: false, value: 0 }
}, { available: false, value: 0 })
function scrollToItem(scrollArea, item, topPad, botPad, resetTop) {
  const flick = item && scrollArea ? scrollArea.contentItem : null
  if (!flick || flick.contentY === undefined) return
  if (resetTop) return flick.contentY = 0
  const maxY = Math.max(0, (flick.contentHeight || 0) - flick.height)
  const top = item.mapToItem(flick.contentItem || flick, 0, 0).y
  const bot = top + (item.height || 0)
  if (top < flick.contentY + topPad) flick.contentY = clampNumber(top - topPad, 0, 0, maxY)
  else if (bot > flick.contentY + flick.height - botPad) flick.contentY = clampNumber(bot + botPad - flick.height, 0, 0, maxY)
}
function streamDirectionMatch(node, wantSink, tokens) {
  try {
    if (!node || !node.isStream) return false
    if (node.isSink === wantSink) return true
    return node.isSink !== !wantSink && tokens.some(t => String(node.type || "").indexOf(t) !== -1)
  } catch (e) { return false }
}
const isPlaybackStream = node => streamDirectionMatch(node, true, ["Stream/Output/Audio", "AudioOutStream", "Output"])
const isRecordingStream = node => streamDirectionMatch(node, false, ["Stream/Input/Audio", "AudioInStream", "Input"])
function isAudioSource(node) {
  try {
    return !!node && !node.isStream && node.isSink !== true
      && (String(node.type || "").includes("Source")
        || (node.isSink === false && !!node.audio)
        || String(rawProps(node)["media.class"] || "") === "Audio/Source/Virtual")
  } catch (e) { return false }
}
function isInternalAudioNode(name, properties) {
  try {
    if (properties && typeof properties === "object" && String(properties["application.id"] || "") === "ssupt.audio-control")
      return true
    if (!name) return false
    const raw = typeof name === "string" ? name : String(name)
    const c0 = raw.charCodeAt(0)
    return (c0 === 113 || c0 === 81 || c0 === 111 || c0 === 79 || c0 <= 32 || c0 >= 128) && RE_INTERNAL.test(raw.trim().toLowerCase())
  } catch (e) { return false }
}
const isFallbackOutput = (node, name, props) =>
  (name !== undefined ? name : nodeName(node)) === "auto_null" || isTrueFlag((props || rawProps(node))["wireplumber.is-fallback"])
function isMonitorSource(node, name, props) {
  try {
    return !!node && ((name !== undefined ? name : nodeName(node)).toLowerCase().endsWith(".monitor")
      || String((props || rawProps(node))["device.class"] || "").toLowerCase() === "monitor")
  } catch (e) { return false }
}
const usableInputNode = (node, inputLoopbacks, outputs) => tryOr(() => {
  if (!node || node.ready !== true || node.isStream === true || node.isSink === true) return false
  const virtualInput = !node.audio ? virtualInputState(node, outputs) : null
  if (!node.audio && !virtualInput) return false
  const name = nodeName(node)
  const p = rawProps(node)
  if (!name || (!virtualInput && !isAudioSource(node)) || isMonitorSource(node, name, p) || isInternalAudioNode(name, p))
    return false
  if (!isTrueFlag(p["bluez5.loopback"])) return true
  const serial = nodeSerial(node)
  return !!serial && mapValue(inputLoopbacks, nodeObjectId(node), null) === serial
}, false)
const inputPeakSupported = node => tryOr(() => {
  if (!node || node.audio === null) return false
  const p = rawProps(node)
  if (String(p["media.class"] || "") === "Audio/Source/Virtual"
      || String(p["factory.name"] || "") === "support.null-audio-sink") return false
  const raw = String(p["audio.position"] || "")
  const pos = raw ? (raw.match(/"(?:[^"\\]|\\.)*"|[^\s,\[\]]+/g) || []) : []
  return !pos.length || pos.some(s => !/^AUX\d+$/i.test(s.charCodeAt(0) === 34 ? JSON.parse(s) : s))
}, false)
const capturesSinkMonitor = node => tryOr(() => isTrueFlag(rawProps(node)["stream.capture.sink"]), false)
// A passive filter input can keep the peak meter (and the mic) alive by itself.
// Only omit the module's generated capture stream. Keep ambiguous recorders visible.
function isPassiveFilterInput(p) {
  const group = p["node.link-group"]
  return typeof group === "string" && group === p["node.group"] && /^filter-chain-[0-9]+-[0-9]+$/.test(group)
    && p["media.class"] === "Stream/Input/Audio" && isTrueFlag(p["node.passive"]) && isTrueFlag(p["node.virtual"])
}
const microphoneRecordingStreams = streams => Array.isArray(streams) ? streams.filter(s => tryOr(() => {
  const p = rawProps(s)
  return !isTrueFlag(p["stream.monitor"]) && p["media.category"] !== "Monitor" && !isTrueFlag(p["stream.capture.sink"])
    && !isPassiveFilterInput(p)
}, true)) : []
function classifyAudioNodes(nodes, platformHints, outputs) {
  const values = isList(nodes) ? nodes : []
  const limit = Math.min(values.length, 4096)
  const hasReplaced = !!platformHints && Array.isArray(platformHints.replaced) && platformHints.replaced.length > 0
  const nodeNames = hasReplaced ? takeBounded(values, 4096, 4096, nodeName) : null
  const isPlatformHidden = platformNodeFilter(platformHints, nodeNames)
  const r = { sinks: [], sources: [], playbackStreams: [], recordingStreams: [], isPlatformHidden }
  for (let i = 0; i < limit; i++) {
    try {
      const node = values[i]
      if (!node) continue
      const name = nodeName(node)
      if (isPlatformHidden(name)) continue
      const p = rawProps(node)
      if (node.isSink === true && name.charCodeAt(0) === 111) {
        const isGroup = RE_GROUP_SINK.test(name)
        if (isGroup || name === "omarchy_speaker_tuning") {
          if ((node.ready !== true || (isGroup ? isManagedOutputGroupSink(node) : p["media.class"] === "Audio/Sink"))
              && r.sinks.length < 512) r.sinks.push(node)
          continue
        }
      }
      if (isInternalAudioNode(name, p)) continue
      if (node.isStream) {
        if (isPlaybackStream(node) && r.playbackStreams.length < 512) r.playbackStreams.push(node)
        else if (isRecordingStream(node) && r.recordingStreams.length < 512) r.recordingStreams.push(node)
      } else if (node.isSink === true) {
        if (r.sinks.length < 512 && !isFallbackOutput(node, name, p)) r.sinks.push(node)
      } else if (r.sources.length < 512 && (isAudioSource(node) || !!lookupVirtualInput(node, outputs))
          && !isMonitorSource(node, name, p)) r.sources.push(node)
    } catch (e) { }
  }
  return r
}
const listSnapshot = list => tryOr(() => takeBounded(list, 4096, 4096, x => x), [])
function setMapValue(o, k, v) {
  const key = String(k)
  if (key === "__proto__") Object.defineProperty(o, key, { value: v, writable: true, enumerable: true, configurable: true })
  else o[key] = v
}
function parseJsonObject(raw, maxLen) {
  const text = String(raw === undefined || raw === null ? "" : raw)
  return text.length > maxLen ? null : tryOr(() => objOrEmpty(JSON.parse(text || "{}")), {})
}
function uniqueLast(arr, maxScan, maxOut, fn) {
  const out = []
  if (!Array.isArray(arr)) return out
  const seen = Object.create(null)
  for (let i = Math.min(arr.length, maxScan) - 1; i >= 0 && out.length < maxOut; i--) {
    const item = fn(arr[i])
    if (!item || seen[item[0]]) continue
    seen[item[0]] = true
    out.push(item[1])
  }
  return out.reverse()
}
function parseBoundedMap(raw, maxInspect, maxCount, keyFn, valFn) {
  const out = {}
  if (!isPlainObject(raw)) return out
  for (const [k, v] of uniqueLast(Object.keys(raw), maxInspect, maxCount, k => {
    const nk = keyFn(k)
    const nv = valFn(raw[k])
    return nk && nv ? [nk, [nk, nv]] : null
  })) setMapValue(out, k, v)
  return out
}
function parseAudioPreferences(raw) {
  const parsed = parseJsonObject(raw, 1048576) || {}
  const def = objOrEmpty(parsed.defaults)
  return {
    version: 1,
    defaults: { output: sanitizeIdentifier(def.output, 160), input: sanitizeIdentifier(def.input, 160) },
    bluetoothProfiles: parseBoundedMap(parsed.bluetoothProfiles, 512, 128,
      a => strictMac(String(a || "")), v => sanitizeIdentifier(v, 160))
  }
}
function preferredAudioNodeName(preferences, direction, liveNode, nodes) {
  const def = preferences && preferences.defaults
  const saved = def && (direction === "output" || direction === "input") ? String(def[direction] || "") : ""
  const liveName = nodeName(liveNode)
  if (!saved && !liveName) return ""
  const values = isList(nodes) ? nodes : []
  let sm = 0
  let lm = 0
  for (let i = 0, limit = Math.min(values.length, 4096); i < limit && ((saved && sm < 2) || (liveName && lm < 2)); i++) {
    const name = nodeName(values[i])
    if (saved && name === saved) sm++
    if (liveName && name === liveName) lm++
  }
  return saved && sm === 1 ? saved : (liveName && lm <= 1 ? liveName : "")
}
function parseAudioOpenRequest(raw) {
  const parsed = parseJsonObject(raw, 4096)
  const tab = parsed && parsed.view !== "quick" && typeof parsed.tab === "string" ? mapValue(TABS, parsed.tab, -1) : -1
  return !parsed || parsed.view === "quick" ? { advanced: false, tab: 0 }
    : { advanced: parsed.view === "advanced" || parsed.advanced === true || tab >= 0, tab: Math.max(0, tab) }
}
function sanitizeSceneString(value, fallback, maximumLength) {
  if (value === undefined || value === null || value === "") return fallback
  let text = typeof value === "string" ? value : String(value)
  const len = text.length
  if (!len) return fallback
  const first = text.charCodeAt(0)
  const last = text.charCodeAt(len - 1)
  if (first > 32 && first < 127 && last > 32 && last < 127) {
    let clean = true
    let prevSpace = false
    for (let i = 1; i < len - 1; i++) {
      const c = text.charCodeAt(i)
      if (c > 32 && c < 127) prevSpace = false
      else if (c === 32 && !prevSpace) prevSpace = true
      else {
        clean = false
        break
      }
    }
    if (clean) return maximumLength && len > maximumLength ? text.slice(0, maximumLength) : text
  }
  text = text.replace(RE_SEP_G, " ").trim()
  if (!text) return fallback
  return maximumLength && text.length > maximumLength ? Array.from(text).slice(0, maximumLength).join("") : text
}
function sanitizeIdentifier(value, maximumLength) {
  if (typeof value !== "string" || !value.length) return ""
  let count = 0
  for (let i = 0; i < value.length; i++) {
    const c = value.charCodeAt(i)
    if (c <= 31 || (c >= 127 && (c <= 159 || c === 0x200e || c === 0x200f
        || (c >= 0x2028 && c <= 0x202e) || (c >= 0x2066 && c <= 0x2069)))) return ""
    if (c >= 0xd800 && c <= 0xdbff && value.charCodeAt(i + 1) >= 0xdc00 && value.charCodeAt(i + 1) <= 0xdfff) i++
    if (maximumLength && ++count > maximumLength) return ""
  }
  return value
}
function asciiLower(text) {
  let hasUpper = false
  let ascii = true
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i)
    if (c >= 65 && c <= 90) hasUpper = true
    else if (c >= 128) ascii = false
  }
  return !hasUpper ? text : (ascii ? text.toLowerCase() : text.replace(RE_UPPER, ch => ch.toLowerCase()))
}
function normalizeAppKey(value) {
  const cleaned = sanitizeSceneString(value, "", 120)
  return cleaned ? asciiLower(cleaned) : ""
}
function sceneSummary(scene, tr) {
  if (!scene || typeof scene !== "object") return ""
  const d = scene.defaults
  const cnt = (list, key, one, other) => list && list.length > 0 ? trPlural(tr, key, list.length, one, other) : ""
  const def = d && d.output && d.input ? trText(tr, "scene.summary.defaults", "defaults")
    : (d && d.output ? trText(tr, "scene.summary.defaultOutput", "default output")
      : (d && d.input ? trText(tr, "scene.summary.defaultInput", "default input") : ""))
  return [
    cnt(scene.devices, "scene.summary.devices", "%1 device", "%1 devices"),
    def,
    cnt(scene.ports, "scene.summary.ports", "%1 port", "%1 ports"),
    cnt(scene.profiles, "scene.summary.profiles", "%1 profile", "%1 profiles")
  ].filter(Boolean).join(" · ") || trText(tr, "scene.summary.empty", "Empty scene")
}
function uniqueIdList(value, maxScan, maxOut, filter) {
  return uniqueLast(value, maxScan, maxOut, raw => {
    const entry = sanitizeIdentifier(raw, 160)
    return entry && (!filter || filter(entry)) ? [entry, entry] : null
  })
}
function parseAudioRules(raw) {
  const parsed = parseJsonObject(raw, 1048576) || {}
  const seen = Object.create(null)
  const appRules = uniqueLast(parsed.appRules, 256, 64, rule => {
    if (!rule || typeof rule !== "object" || (rule.direction !== "recording" && rule.direction !== "playback")) return null
    const app = normalizeAppKey(rule.app)
    const target = sanitizeIdentifier(rule.target, 160)
    return app && target ? [rule.direction + ":" + app, { app, direction: rule.direction, target }] : null
  })
  const outputGroups = Array.isArray(parsed.outputGroups) ? takeBounded(parsed.outputGroups, 64, 16, group => {
    if (!isPlainObject(group)) return undefined
    const gid = typeof group.id === "string" && /^[0-9a-f]{16}$/.test(group.id) ? group.id : ""
    const gname = sanitizeSceneString(group.name, "", 48)
    const gkey = "n:" + asciiLower(gname)
    const sink = gid ? "omarchy_audio_group_" + gid : ""
    if (!gid || !gname || group.sink !== sink || seen["i:" + gid] || seen[gkey]) return undefined
    const members = uniqueIdList(group.members, 32, 32, m => /^[A-Za-z0-9_.:-]{1,160}$/.test(m) && !RE_GROUP_SINK.test(m)).sort()
    const mkey = "m:" + members.join("\u001f")
    if (members.length < 2 || members.length > 8 || seen[mkey]) return undefined
    seen["i:" + gid] = seen[gkey] = seen[mkey] = true
    return { id: gid, name: gname, sink, members }
  }) : []
  const devices = objOrEmpty(parsed.devices)
  return {
    version: 1, appRules, outputGroups,
    devices: {
      aliases: parseBoundedMap(devices.aliases, 256, 128, k => sanitizeIdentifier(k, 160), v => sanitizeSceneString(v, "", 80)),
      favorites: uniqueIdList(devices.favorites, 256, 64),
      hidden: uniqueIdList(devices.hidden, 256, 64)
    }
  }
}

function outputGroupForSink(groups, sinkName) {
  const name = sanitizeIdentifier(sinkName, 160)
  return name && Array.isArray(groups) ? groups.slice(0, 64).find(g => g && g.sink === name) || null : null
}
function outputGroupFallbackMember(group, liveSinkNames) {
  const members = group && Array.isArray(group.members) ? group.members : []
  const live = Array.isArray(liveSinkNames) ? liveSinkNames : []
  if (!members.length || !live.length) return ""
  const counts = Object.create(null)
  for (let i = 0; i < live.length && i < 512; i++)
    if (typeof live[i] === "string") counts[live[i]] = (counts[live[i]] || 0) + 1
  for (let i = 0; i < members.length && i < 8; i++) {
    const m = sanitizeIdentifier(members[i], 160)
    if (m && !RE_GROUP_SINK.test(m) && counts[m] === 1) return m
  }
  return ""
}
const isOutputGroupSink = v => RE_GROUP_SINK.test(String(typeof v === "string" ? v : nodeName(v) || ""))
function isManagedOutputGroupSink(node) {
  return tryOr(() => {
    const name = node && node.isSink === true ? nodeName(node) : ""
    const p = RE_GROUP_SINK.test(name) ? rawProps(node) : null
    if (!p || !isTrueFlag(p["node.virtual"])) return false
    const owner = String(p["application.id"] || "")
    const gid = String(p["omarchy.audio.group.id"] || "")
    const desc = String(p["node.description"] || p["device.description"] || node.description || "")
    return (owner === "ssupt.audio-control" && gid === name.substring(20))
      || (owner === "" && gid === "" && desc === "Omarchy_Output_Group")
  }, false)
}
const isOutputGroupMemberSink = node => tryOr(() => {
  if (!node || node.ready !== true || node.isSink !== true || node.isStream === true || isOutputGroupSink(node)) return false
  const p = rawProps(node)
  const cls = String(p["device.class"] || "").toLowerCase()
  const fac = String(p["factory.name"] || "").toLowerCase()
  return !isTrueFlag(p["node.virtual"]) && cls !== "filter" && cls !== "monitor"
    && !fac.includes("null-audio-sink") && !fac.includes("filter-chain")
    && String(p["application.id"] || "") !== "ssupt.audio-control"
}, false)
function findAppRule(rules, direction, appKey) {
  const key = normalizeAppKey(appKey)
  return key && Array.isArray(rules) ? rules.slice(0, 256).find(r => r.direction === direction && r.app === key) || null : null
}
function availableRuleApplicationLabels(playbackStreams, recordingStreams, rules) {
  const candidates = []
  const byKey = Object.create(null)
  const scan = (src, dir) => {
    const values = isList(src) ? src : []
    for (let i = 0; i < values.length && i < 512; i++) {
      try {
        const node = values[i]
        if (!node || node.ready !== true || !node.audio) continue
        const label = sanitizeSceneString(rawStreamLabel(node), "", 120)
        if (!label) continue
        const key = asciiLower(label)
        let cand = byKey[key]
        if (!cand) {
          if (candidates.length >= 512) continue
          cand = byKey[key] = { key, label, playback: false, recording: false }
          candidates.push(cand)
        }
        cand[dir] = true
      } catch (e) { }
    }
  }
  scan(playbackStreams, "playback")
  scan(recordingStreams, "recording")
  const ruleSet = Object.create(null)
  const rawRules = Array.isArray(rules) ? rules : []
  for (let r = 0; r < rawRules.length && r < 256; r++)
    if (rawRules[r] && (rawRules[r].direction === "playback" || rawRules[r].direction === "recording"))
      ruleSet[rawRules[r].direction + ":" + rawRules[r].app] = true
  return candidates.filter(c => (c.playback && !ruleSet["playback:" + c.key])
    || (c.recording && !ruleSet["recording:" + c.key])).map(c => c.label)
}
function deviceSortComparator(favorites) {
  const ranks = Object.create(null)
  if (Array.isArray(favorites))
    for (let i = 0; i < favorites.length; i++) if (ranks[String(favorites[i])] === undefined) ranks[String(favorites[i])] = i
  const keyOf = x => { try { return String(x && typeof x === "object" ? x.name || "" : x || "") } catch (e) { return "" } }
  return (a, b) => {
    const ra = ranks[keyOf(a)]
    const rb = ranks[keyOf(b)]
    return ra === undefined && rb === undefined ? 0 : (ra === undefined ? 1 : (rb === undefined ? -1 : ra - rb))
  }
}

const emptyAudioDiagnostics = () => ({
  version: 1, generatedAt: "", healthy: false,
  versions: { plugin: "", pipewire: "", wireplumber: "" },
  graph: { available: false, active: false, source: "configured", rate: 0, quantum: 0, latencyMs: 0, loadPercent: -1, errors: 0, activeNodes: 0 },
  defaults: { output: "", input: "" }, services: [], devices: [], routes: [],
  capabilities: { speakerTest: false, supportReport: false, clipboard: false, recovery: false, topology: false },
  warnings: []
})
function normalizeAudioDiagnostics(parsed) {
  if (!isPlainObject(parsed) || parsed.version !== 1 || !parsed.graph || typeof parsed.graph !== "object"
      || !Array.isArray(parsed.services) || !Array.isArray(parsed.devices)
      || !Array.isArray(parsed.routes) || !Array.isArray(parsed.warnings))
    return { valid: false, value: emptyAudioDiagnostics() }
  const str = sanitizeSceneString
  const ic = (v, max) => Math.round(clampNumber(v, 0, 0, max))
  const ver = objOrEmpty(parsed.versions)
  const g = parsed.graph
  const def = objOrEmpty(parsed.defaults)
  const caps = objOrEmpty(parsed.capabilities)
  const seenW = Object.create(null)
  return {
    valid: true,
    value: {
      version: 1, generatedAt: str(parsed.generatedAt, "", 64), healthy: parsed.healthy === true,
      versions: { plugin: str(ver.plugin, "", 32), pipewire: str(ver.pipewire, "", 32), wireplumber: str(ver.wireplumber, "", 32) },
      graph: {
        available: g.available === true, active: g.active === true, source: g.source === "active" ? "active" : "configured",
        rate: ic(g.rate, 768000), quantum: ic(g.quantum, 1048576), latencyMs: clampNumber(g.latencyMs, 0, 0, 60000),
        loadPercent: clampNumber(g.loadPercent, -1, -1, 100000), errors: ic(g.errors, 1000000000), activeNodes: ic(g.activeNodes, 1000000)
      },
      defaults: { output: sanitizeIdentifier(def.output, 240), input: sanitizeIdentifier(def.input, 240) },
      capabilities: {
        speakerTest: caps.speakerTest === true, supportReport: caps.supportReport === true,
        clipboard: caps.clipboard === true, recovery: caps.recovery === true, topology: caps.topology === true
      },
      services: takeBounded(parsed.services, 32, 8, s => {
        const sn = s && typeof s === "object" ? str(s.name, "", 80) : ""
        return sn ? {
          name: sn, label: str(s.label, sn, 80), loadState: str(s.loadState, "unknown", 32),
          activeState: str(s.activeState, "unknown", 32), subState: str(s.subState, "unknown", 32),
          active: s.active === true, restarts: ic(s.restarts, 1000000)
        } : undefined
      }),
      devices: takeBounded(parsed.devices, 256, 64, d => {
        if (!d || typeof d !== "object" || (d.direction !== "input" && d.direction !== "output")) return undefined
        const dn = str(d.name, "", 240)
        const dl = str(d.label, dn, 160)
        return dn && dl ? {
          direction: d.direction, name: dn, label: dl, state: str(d.state, "unknown", 32),
          format: str(d.format, "", 96), channelMap: str(d.channelMap, "", 240), channels: ic(d.channels, 64),
          port: str(d.port, "", 160), profile: str(d.profile, "", 160), codec: str(d.codec, "", 64),
          bluetooth: d.bluetooth === true, default: d.default === true
        } : undefined
      }),
      routes: takeBounded(parsed.routes, 256, 64, rt => {
        if (!rt || typeof rt !== "object" || !Array.isArray(rt.labels)
            || (rt.direction !== "recording" && rt.direction !== "playback")) return undefined
        const labels = []
        for (let l = 0; l < rt.labels.length && labels.length < 16; l++) {
          const rl = str(rt.labels[l], "", 160)
          if (rl && labels[labels.length - 1] !== rl) labels.push(rl)
        }
        return labels.length >= 2 ? { direction: rt.direction, labels } : undefined
      }),
      warnings: takeBounded(parsed.warnings, 128, 32, raw => {
        const w = str(raw, "", 240)
        if (!w || seenW[w]) return undefined
        seenW[w] = true
        return w
      })
    }
  }
}

function balanceValue(left, right) {
  const l = nonNegative(left)
  const r = nonNegative(right)
  const peak = Math.max(l, r)
  return peak === 0 ? 0 : (r >= l ? 1 - l / peak : -(1 - r / peak))
}
function audioMeterLevel(peaks, volumes, peak, volume, muted) {
  if (muted) return 0
  let level = 0
  if (isList(peaks) && isList(volumes) && peaks.length > 0 && peaks.length <= 64 && peaks.length === volumes.length)
    for (let i = 0; i < peaks.length; i++) level = Math.max(level, nonNegative(peaks[i]) * nonNegative(volumes[i]))
  else level = nonNegative(peak) * nonNegative(volume)
  return Math.min(1, level)
}
function outputVolumeName(volume, muted, tr) {
  if (muted) return trText(tr, "level.muted", "Muted")
  const p = Math.round(nonNegative(volume) * 100)
  const band = VOLUME_BANDS.find(b => p >= b[0])
  return band ? trText(tr, band[1], band[2]) : trText(tr, "level.silenced", "Silenced")
}
function uniqueNodeById(nodes, wantId) {
  if (!nodes || nodes.length > 4096 || !wantId) return null
  let match = null
  for (let i = 0; i < nodes.length; i++) {
    if (!nodes[i] || nodeObjectId(nodes[i]) !== wantId) continue
    if (match) return null
    match = nodes[i]
  }
  return match
}
const liveOutputNode = (nodes, identity) => identity && identity.serial ? tryOr(() => {
  const node = uniqueNodeById(nodes, String(identity.id))
  return node && nodeSerial(node) === identity.serial && node.ready === true
    && node.isSink === true && !!node.audio && !isFallbackOutput(node) ? node : null
}, null) : null
const validVolumeResolution = o => o && o.volume && o.volume.source && o.volume.target
  && o.volume.source.generation === o.volume.target.generation ? o.volume : null
function outputDefaultNode(nodes, selected, outputs) {
  return liveOutputNode(nodes, { id: nodeObjectId(selected), serial: nodeSerial(selected) })
    || (validVolumeResolution(outputs) ? liveOutputNode(nodes, outputs.volume.source) : null)
}
function outputVolumeNode(nodes, selected, outputs) {
  const res = validVolumeResolution(outputs)
  return res && selected && nodeObjectId(selected) === String(res.source.id) && nodeSerial(selected) === res.source.serial
    ? (liveOutputNode(nodes, res.target) || selected) : selected
}
const isMutableAudioNode = (nodes, node, outputs) => tryOr(() =>
  !!node && node.ready === true && (!!node.audio || !!virtualInputState(node, outputs))
    && uniqueNodeById(nodes, nodeObjectId(node)) === node, false)

function audioProfileLabel(profile, bluetooth, tr) {
  if (!profile) return trText(tr, "common.unknown", "Unknown")
  if (profile.value === "off") return trText(tr, "profile.off", "Off")
  const desc = sanitizeSceneString(profile.label || profile.value, trText(tr, "common.unknown", "Unknown"), 160)
  if (!bluetooth) return desc
  const m = desc.match(/codec\s+([^\)]+)/i)
  const codec = m ? (m[1].toUpperCase() === "MSBC" ? "mSBC" : m[1].toUpperCase()) : ""
  if (Number(profile.sources || 0) > 0) {
    return codec ? trFormat(tr, "profile.headsetWithCodec", "Headset (%1, microphone)", [codec])
      : trText(tr, "profile.headset", "Headset (microphone)")
  }
  if (Number(profile.sinks || 0) > 0) {
    return codec ? trFormat(tr, "profile.highFidelityWithCodec", "High fidelity (%1, no microphone)", [codec])
      : trText(tr, "profile.highFidelity", "High fidelity (no microphone)")
  }
  return desc
}
const audioProfileOptions = (card, tr) => card && isList(card.profiles)
  ? takeBounded(card.profiles, 256, 64, p => ({ value: p.value, label: audioProfileLabel(p, card.bluetooth, tr) })) : []
const audioCardsByBluetooth = (cards, bluetooth) => Array.isArray(cards)
  ? takeBounded(cards, 256, 64, c => c && c.bluetooth === bluetooth ? c : undefined) : []
function friendlyDeviceLabel(text) {
  const label = sanitizeSceneString(text, "", 160)
  return !label || !RE_FRIENDLY.test(label) ? label : label.replace(/^sof-soundwire\s+/i, "")
    .replace(/^built-?in audio\s+/i, "").replace(/\s+(?:Output|Input)$/i, "").replace(/\bMicrophones\b/g, "Microphone")
}
function nodeName(node) {
  try { return node && typeof node.name === "string" ? sanitizeIdentifier(node.name, 160) : "" } catch (e) { return "" }
}
const nodeProps = node => tryOr(() => node && node.ready && node.properties ? node.properties : {}, {})
function nodeSerial(node) {
  try { return digitString(rawProps(node)["object.serial"]) } catch (e) { return "" }
}
function nodeObjectId(node) {
  try {
    if (!node) return ""
    const rawD = node.id == null ? "" : String(node.id)
    const rawP = rawProps(node)["object.id"]
    const strP = rawP == null ? "" : String(rawP)
    const d = digitString(rawD)
    const p = digitString(strP)
    return (rawD && !d) || (strP && !p) || (d && p && d !== p) ? "" : (d || p)
  } catch (e) { return "" }
}
function uniqueNodeSerial(nodes, node) {
  const serial = nodeSerial(node)
  if (!serial || !isList(nodes) || nodes.length > 4096) return ""
  let matches = 0
  for (let i = 0; i < nodes.length; i++) if (nodeSerial(nodes[i]) === serial && ++matches > 1) return ""
  return matches === 1 ? serial : ""
}
function routeTargetIndex(nodes) {
  // The picker addresses nodes by serial, WirePlumber by name. Both must
  // resolve uniquely, including nodes that platform hints hide from pickers.
  const index = { names: Object.create(null), serials: Object.create(null) }
  if (!isList(nodes) || nodes.length > 4096) return index
  for (let i = 0; i < nodes.length; i++) {
    const name = nodeName(nodes[i])
    const serial = nodeSerial(nodes[i])
    if (name) index.names[name] = (index.names[name] || 0) + 1
    if (serial) index.serials[serial] = (index.serials[serial] || 0) + 1
  }
  return index
}
function routeTargetSerial(node, index) {
  const serial = nodeSerial(node)
  return !index || (index.serials[serial] === 1 && index.names[nodeName(node)] === 1) ? serial : ""
}
function deviceRouteOptions(devices, defaultDevice, followKey, followFallback, labelFor, tr, index) {
  const followLabel = trText(tr, followKey, followFallback)
  const alwaysTemplate = trText(tr, "route.alwaysUse", "Always use %1")
  const formatAlways = name => String(alwaysTemplate).replace(/%1/g, () => String(name))
  labelFor = labelFor || (n => nodeLabel(n, tr))
  const values = Array.isArray(devices) ? devices : []
  if (values.length > 4096) return []
  const limit = Math.min(values.length, 512)
  const defSerial = routeTargetSerial(defaultDevice, index)
  const counts = Object.create(null)
  const serials = new Array(limit)
  let defIdx = -1
  for (let i = 0; i < values.length; i++) {
    const s = routeTargetSerial(values[i], index)
    if (i < limit) serials[i] = s
    if (!s) continue
    counts[s] = (counts[s] || 0) + 1
    if (defIdx === -1 && s === defSerial) defIdx = i
  }
  const options = []
  const defCount = defSerial ? (counts[defSerial] || 0) : 0
  if (defSerial && defCount <= 1) options.push({ value: "default:" + defSerial, label: followLabel })
  if (defSerial && defCount === 1 && defIdx >= 0)
    options.push({ value: "override:" + defSerial, label: formatAlways(labelFor(values[defIdx])) })
  for (let i = 0; i < limit && options.length < 513; i++)
    if (serials[i] && counts[serials[i]] === 1 && serials[i] !== defSerial)
      options.push({ value: "override:" + serials[i], label: formatAlways(labelFor(values[i])) })
  return options
}
const streamOutputOptions = (o, d, f, tr, g) => deviceRouteOptions(o, d, "route.followDefaultOutput", "Follow default output", f, tr, g)
const recordingInputOptions = (i, d, f, tr, g) => deviceRouteOptions(i, d, "route.followDefaultInput", "Follow default input", f, tr, g)
function streamCanChangeDestination(options, targetSerial, currentMode) {
  if (!targetSerial || !isList(options)) return false
  let canFollowCurrent = false
  let canKeepOverride = false
  for (let i = 0; i < options.length && i < 513; i++) {
    const parsed = parseStreamOutputOption(options[i] && typeof options[i] === "object" ? options[i].value : options[i])
    if (parsed.sink && parsed.sink !== targetSerial) return true
    if (parsed.sink === targetSerial && parsed.mode === "default") canFollowCurrent = true
    if (parsed.sink === targetSerial && parsed.mode === "override") canKeepOverride = true
  }
  return currentMode === "override" && canFollowCurrent && !canKeepOverride
}
function parseStreamOutputOption(value) {
  const text = String(value || "")
  const sep = text.indexOf(":")
  const mode = sep > 0 ? text.substring(0, sep) : ""
  const sink = sep > 0 ? text.substring(sep + 1) : ""
  return (mode === "default" || mode === "override") && isDigits(sink) ? { mode, sink } : { mode: "", sink: "" }
}
function nodeLabel(node, tr) {
  const unknown = trText(tr, "common.unknown", "Unknown")
  return tryOr(() => {
    if (!node) return unknown
    const p = rawProps(node)
    const nick = friendlyDeviceLabel(node.nickname || node.nick || p["node.nick"] || p["device.profile.description"] || "")
    if (!nick) return friendlyDeviceLabel(node.description || p["node.description"] || nodeName(node) || unknown)
    if (String(p["api.alsa.open.ucm"]) === "true") {
      const port = friendlyDeviceLabel(p["device.profile.description"] || "")
      if (nick === friendlyDeviceLabel(p["alsa.card_name"] || "") && port && port !== nick) return nick + " · " + port
    }
    return nick
  }, unknown)
}
function nodeTextBlob(node, sinkExtra) {
  const p = rawProps(node)
  let blob = (node.name || "") + " " + (node.description || "") + " " + (node.nickname || "") + " " + (p["device.icon-name"] || "")
  if (sinkExtra) blob += " " + (p["device.product.name"] || "") + " " + (p["node.description"] || "") + " " + (p["node.nick"] || "")
  return blob.toLowerCase()
}
const isHeadphones = node => tryOr(() => !!node && RE_HEADPHONES.test(nodeTextBlob(node, true)), false)
const sinkGlyph = node => tryOr(() => {
  if (!node) return "󰓃"
  const b = nodeTextBlob(node, true)
  return RE_HEADPHONES.test(b) ? "󰋋" : b.includes("bluetooth") ? "󰂯" : (b.includes("hdmi") || b.includes("display") ? "󰍹" : "󰓃")
}, "󰓃")
const sourceGlyph = node => tryOr(() => {
  if (!node) return "󰍬"
  const b = nodeTextBlob(node, false)
  return b.includes("headset") ? "󰋋" : b.includes("bluetooth") ? "󰂯" : (b.includes("webcam") || b.includes("camera") ? "󰄀" : "󰍬")
}, "󰍬")

const friendlyStreamLabel = label => {
  const c = sanitizeSceneString(label, "", 160)
  return c ? mapValue(KNOWN_STREAMS, c.toLowerCase(), c) : ""
}
const streamLabelKey = normalizeAppKey
const streamLabelIsGeneric = label => normalizeAppKey(label) === "audio-src"
function rawStreamLabel(node) {
  return tryOr(() => {
    if (!node) return ""
    const p = rawProps(node)
    return p["application.name"] || node.description || p["media.name"] || p["node.name"] || node.name
  }, "")
}
const mprisPlayerLabel = player => tryOr(() => player ? friendlyStreamLabel(player.identity || player.desktopEntry || "") : "", "")
const mprisPlayerIsProxy = player => tryOr(() =>
  String(player && player.dbusName || "").toLowerCase().includes("playerctld")
  || String(player && player.desktopEntry || "").toLowerCase() === "playerctld", false)
const streamRepresentsMprisPlayer = (s, p) => keysMatch(normalizeAppKey(friendlyStreamLabel(s)), normalizeAppKey(p))
function extractStreamKeys(streams) {
  const values = isList(streams) ? streams : []
  const seen = Object.create(null)
  const list = []
  let minLen = Infinity
  for (let i = 0; i < values.length && i < 512; i++) {
    const key = normalizeAppKey(rawStreamLabel(values[i]))
    if (!key || key === "audio-src" || seen[key]) continue
    seen[key] = true
    list.push(key)
    if (key.length < minLen) minLen = key.length
  }
  return { seen, list, minLen, joined: list.length ? "\u0000" + list.join("\u0000") + "\u0000" : "" }
}
function matchesAnyStreamKey(sk, playerKey) {
  if (!playerKey || !sk.list.length) return false
  if (sk.seen[playerKey] || sk.joined.indexOf(playerKey) !== -1) return true
  return playerKey.length > sk.minLen && sk.list.some(k => k.length < playerKey.length && playerKey.indexOf(k) !== -1)
}
function mprisLabelsFor(players, predicate) {
  const values = isList(players) ? players : []
  const counts = [0, 0, 0, 0]
  const first = ["", "", "", ""]
  for (let i = 0; i < values.length && i < 256; i++) {
    try {
      const pl = values[i]
      if (!pl || (!pl.isPlaying && !pl.canPlay)) continue
      const label = mprisPlayerLabel(pl)
      if (!label || !predicate(label)) continue
      const proxy = mprisPlayerIsProxy(pl) ? 1 : 0
      if (pl.isPlaying && ++counts[proxy] === 1) first[proxy] = label
      if (++counts[2 + proxy] === 1) first[2 + proxy] = label
    } catch (e) { }
  }
  return counts[0] === 1 ? first[0] : counts[0] === 0 && counts[1] === 1 ? first[1]
    : counts[2] === 1 ? first[2] : (counts[2] === 0 && counts[3] === 1 ? first[3] : "")
}
function matchingMprisStreamLabel(label, players) {
  if (streamLabelIsGeneric(label)) return ""
  const sk = normalizeAppKey(friendlyStreamLabel(label))
  return sk ? mprisLabelsFor(players, pl => keysMatch(sk, normalizeAppKey(pl))) : ""
}
function unmatchedMprisStreamLabel(label, players, streams) {
  if (!streamLabelIsGeneric(label)) return ""
  const sk = extractStreamKeys(streams)
  return mprisLabelsFor(players, pl => !matchesAnyStreamKey(sk, normalizeAppKey(pl)))
}
function streamLabel(node, players, streams, tr) {
  const fallback = trText(tr, "common.stream", "Stream")
  if (!node) return fallback
  const label = rawStreamLabel(node)
  const matched = streamLabelIsGeneric(label)
    ? unmatchedMprisStreamLabel(label, players, streams) : matchingMprisStreamLabel(label, players)
  return friendlyStreamLabel(matched || label) || fallback
}
const recordingStreamLabel = (node, tr) => friendlyStreamLabel(rawStreamLabel(node)) || trText(tr, "common.recordingApplication", "Recording application")
const dedupeLabels = (items, mapItem, seen) => takeBounded(items, 512, 512, x => {
  const label = mapItem(x)
  const key = label.length <= 120 ? asciiLower(label) : normalizeAppKey(label)
  if (!label || seen[key]) return undefined
  seen[key] = true
  return label
})
const uniqueRecordingStreamLabels = (streams, tr) => Array.isArray(streams) ? dedupeLabels(streams, n => recordingStreamLabel(n, tr), Object.create(null)) : []
function addedRecordingStreamLabels(previous, current) {
  const seen = Object.create(null)
  if (Array.isArray(previous)) for (let i = 0; i < previous.length && i < 512; i++) seen[normalizeAppKey(previous[i])] = true
  return Array.isArray(current) ? dedupeLabels(current, x => sanitizeSceneString(x, "", 160), seen) : []
}
function normalizeStreamIconName(name) {
  const v = sanitizeSceneString(name, "", 128).replace(RE_DESKTOP, "")
  return /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/.test(v) ? mapValue(ICON_ALIASES, v.toLowerCase(), v) : ""
}
function resolvedStreamLabel(node, players, streams) {
  const raw = rawStreamLabel(node)
  return streamLabelIsGeneric(raw) ? streamLabel(node, players, streams) : raw
}
function streamIconName(node, players, streams) {
  const p = rawProps(node)
  const direct = p["application.icon_name"] || p["application.icon-name"] || ""
  if (direct) return normalizeStreamIconName(direct)
  const values = isList(players) ? players : []
  if (node && values.length > 0) {
    const sk = normalizeAppKey(friendlyStreamLabel(resolvedStreamLabel(node, values, streams)))
    for (let i = 0; sk && i < values.length && i < 256; i++) {
      try {
        const pl = values[i]
        if (pl && pl.desktopEntry && keysMatch(sk, normalizeAppKey(mprisPlayerLabel(pl))))
          return normalizeStreamIconName(String(pl.desktopEntry))
      } catch (e) { }
    }
  }
  const appId = String(p["application.id"] || "")
  if (appId) return normalizeStreamIconName(appId.replace(RE_DESKTOP, ""))
  const bin = String(p["application.process.binary"] || "")
  return bin ? normalizeStreamIconName(bin.split("/").pop()) : mapValue(LABEL_ICONS, normalizeAppKey(rawStreamLabel(node)), "")
}
function pickActiveMprisPlayer(players, streams) {
  const values = isList(players) ? players : []
  if (!values.length) return null
  const sk = extractStreamKeys(streams)
  let best = null
  let bestTier = 8
  for (let i = 0; i < values.length && i < 256; i++) {
    const pl = values[i]
    if (!pl) continue
    const proxy = mprisPlayerIsProxy(pl) ? 1 : 0
    const label = mprisPlayerLabel(pl)
    const hasStream = label !== "" && matchesAnyStreamKey(sk, normalizeAppKey(label))
    let playing = false
    let control = false
    try { playing = pl.isPlaying === true } catch (e) { }
    try { control = pl.canControl === true } catch (e) { }
    const tier = playing ? (hasStream ? proxy : 2 + proxy) : (hasStream ? 4 + proxy : (control ? 6 + proxy : 8))
    if (tier === 0) return pl
    if (tier < bestTier) {
      bestTier = tier
      best = pl
    }
  }
  return best
}
function streamRepresentsPlayer(node, player, players, streams) {
  const pl = node && player ? mprisPlayerLabel(player) : ""
  return !!pl && streamRepresentsMprisPlayer(resolvedStreamLabel(node, players, streams), pl)
}

if (typeof module !== "undefined") {
  module.exports = {
    isPlaybackStream, isRecordingStream, isAudioSource, isInternalAudioNode, isMonitorSource,
    inputPeakSupported, capturesSinkMonitor, microphoneRecordingStreams, classifyAudioNodes,
    listSnapshot, hasOwn, mapValue, normalizedBluetoothAddress, parseAudioPreferences,
    preferredAudioNodeName, parseAudioOpenRequest, sanitizeIdentifier, normalizeAppKey,
    sceneSummary, parseAudioRules, outputGroupForSink, outputGroupFallbackMember,
    isOutputGroupSink, isManagedOutputGroupSink, isOutputGroupMemberSink, findAppRule,
    availableRuleApplicationLabels, deviceSortComparator, emptyAudioDiagnostics,
    normalizeAudioDiagnostics, balanceValue, audioMeterLevel, outputVolumeName,
    outputDefaultNode, usableInputNode, outputVolumeNode, audioProfileLabel,
    audioProfileOptions, audioCardsByBluetooth, friendlyDeviceLabel, nodeName, nodeProps,
    nodeSerial, nodeObjectId, uniqueNodeSerial, routeTargetIndex, routeTargetSerial, streamOutputOptions, recordingInputOptions,
    streamCanChangeDestination, parseStreamOutputOption, nodeLabel, isHeadphones, sinkGlyph,
    sourceGlyph, friendlyStreamLabel, streamLabelKey, streamLabelIsGeneric, rawStreamLabel,
    mprisPlayerLabel, mprisPlayerIsProxy, streamRepresentsMprisPlayer, mprisLabelsFor,
    matchingMprisStreamLabel, unmatchedMprisStreamLabel, streamLabel, recordingStreamLabel,
    uniqueRecordingStreamLabels, addedRecordingStreamLabels, streamIconName,
    pickActiveMprisPlayer, streamRepresentsPlayer, isMutableAudioNode, readyAudioNodes,
    readNodeVolume, readNodeMuted, nodeStereoBalance, scrollToItem,
    parsePlatformAudio, platformHidesNode, virtualInputState
  }
}
