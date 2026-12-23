// Transport state only. Audio policy and graph ownership live in Rust.
const VERSION = 1
const MAX_FRAME = 262144
const MAX_SNAPSHOT = 8388608
const MAX_PENDING = 32
const RE_NON_ASCII = /[^\x00-\x7f]/
const RE_METHOD = /^[a-z._]{1,128}$/

const own = (o, k) => Object.prototype.hasOwnProperty.call(o, k)
const isObject = v => v !== null && typeof v === "object" && !Array.isArray(v)
const isInteger = v => typeof v === "number" && isFinite(v) && Math.floor(v) === v
const isControl = m => m === "hello" || m === "health" || m === "state.subscribe"
const failure = (code, message, unknown) => ({ code, message, outcome: unknown ? "unknown" : "rejected" })

function utf8Length(value) {
  if (!RE_NON_ASCII.test(value)) return value.length
  let count = 0
  for (let i = 0; i < value.length; i++) {
    const c = value.charCodeAt(i)
    if (c < 128) count++
    else if (c < 2048) count += 2
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < value.length
        && value.charCodeAt(i + 1) >= 0xdc00 && value.charCodeAt(i + 1) <= 0xdfff) {
      count += 4
      i++
    } else count += 3
  }
  return count
}

class Client {
  constructor(options) {
    this.options = options
    this.sequence = this.deadline = this.connectionId = 0
    this.clearState()
  }
  clearState() {
    this.pending = Object.create(null)
    this.pendingCount = this.frameDeadline = this.initialSnapshotDeadline = 0
    this.buffer = ""
    this.snapshot = this.info = null
    this.connected = this.negotiated = this.ready = false
  }
  now() { return this.options.now ? this.options.now() : Date.now() }
  hasCapacity() { return this.connected && this.ready && this.pendingCount < MAX_PENDING }
  reject(cb, code, msg) {
    this.callback(cb, null, failure(code, msg, false))
    return ""
  }
  scheduleDeadline(force) {
    let next = this.frameDeadline
    const min = d => { if (d && (!next || d < next)) next = d }
    min(this.initialSnapshotDeadline)
    if (this.snapshot) min(this.snapshot.deadline)
    if (this.pendingCount > 0) for (const id in this.pending) min(this.pending[id].deadline)
    if (next === this.deadline && !force) return
    this.deadline = next
    if (this.options.deadline) this.options.deadline(next)
  }
  callback(cb, result, error) {
    if (!cb) return
    try { cb(result, error) }
    catch (_e) { if (this.options.callbackError) this.options.callbackError() }
  }
  reset(error) {
    const pending = this.pending
    this.clearState()
    this.connectionId++
    if (this.options.ready) this.options.ready(false, null)
    for (const id in pending)
      this.callback(pending[id].callback, null, failure(error.code, error.message, pending[id].mutating))
    this.scheduleDeadline()
  }
  fault(msg) {
    this.reset(failure("protocol_error", msg, false))
    if (this.options.fault) this.options.fault(msg)
    return ""
  }
  open() {
    this.reset(failure("disconnected", "Audio service connection replaced", false))
    this.connected = true
    const cid = this.connectionId
    this.request("hello", {}, (r, err) => {
      if (this.connectionId !== cid || !this.connected) return
      if (err) return this.fault(err.message)
      if (!isObject(r) || r.name !== "omarchy-audio-service" || r.protocolVersion !== VERSION
          || r.transport !== "jsonl-ascii" || r.maxFrameBytes !== MAX_FRAME || r.maxSnapshotBytes !== MAX_SNAPSHOT
          || typeof r.epoch !== "string" || !r.epoch.length
          || !Array.isArray(r.capabilities) || !r.capabilities.includes("state.subscribe"))
        return this.fault("Audio service protocol mismatch")
      if (this.options.expectedBuildId && r.buildId !== this.options.expectedBuildId)
        return this.fault("Audio UI and backend releases do not match; finish updating the plugin")
      this.initialSnapshotDeadline = this.now() + 10000
      this.negotiated = true
      this.info = r
      this.request("state.subscribe", {}, (_r, subErr) => {
        if (this.connectionId === cid && this.connected && subErr) this.fault(subErr.message)
      }, { mutating: false, timeout: 5000 })
    }, { mutating: false, timeout: 5000 })
  }
  request(method, params, cb, settings) {
    settings = settings || {}
    const ctrl = isControl(method)
    if (!this.connected || (!this.ready && !ctrl)) return this.reject(cb, "not_ready", "Audio service is unavailable")
    if (this.pendingCount >= MAX_PENDING) return this.reject(cb, "busy", "Audio service request queue is full")
    if (typeof method !== "string" || !RE_METHOD.test(method) || !isObject(params))
      return this.reject(cb, "invalid_params", "Invalid audio command")
    const id = "qml-" + (++this.sequence)
    let frame = ""
    try { frame = JSON.stringify({ version: VERSION, id, method, params }) + "\n" }
    catch (_e) { return this.reject(cb, "invalid_params", "Could not encode audio command") }
    if (utf8Length(frame) > MAX_FRAME) return this.reject(cb, "too_large", "Audio command is too large")
    this.pending[id] = {
      callback: cb, mutating: settings.mutating !== false && !ctrl, method,
      deadline: this.now() + Math.max(100, Math.min(120000, settings.timeout || 120000))
    }
    this.pendingCount++
    this.scheduleDeadline()
    try { this.options.write(frame) }
    catch (_we) { return this.fault("Could not send audio command") }
    return id
  }
  feed(chunk) {
    if (!this.connected) return
    chunk = String(chunk)
    const len = chunk.length
    if (!len) return
    if (RE_NON_ASCII.test(chunk)) return this.fault("Invalid audio service encoding")
    const hadPartial = this.buffer.length > 0
    let dirty = false
    try {
      let start = 0
      while (start < len) {
        const end = chunk.indexOf("\n", start)
        const stop = end === -1 ? len : end
        if (this.buffer.length + stop - start + 1 > MAX_FRAME) return this.fault("Audio service frame is too large")
        if (end === -1) {
          if (!this.buffer.length) {
            this.frameDeadline = this.now() + 5000
            dirty = true
          }
          this.buffer += start === 0 ? chunk : chunk.substring(start)
          return
        }
        const line = !this.buffer.length
          ? (start === 0 && stop === len ? chunk : chunk.substring(start, stop))
          : this.buffer + chunk.substring(start, stop)
        if (this.buffer.length) {
          this.buffer = ""
          this.frameDeadline = 0
        }
        this.line(line)
        dirty = true
        if (!this.connected) return
        start = end + 1
      }
    } finally {
      if (dirty || !hadPartial) this.scheduleDeadline()
    }
  }
  line(line) {
    let msg
    try { msg = JSON.parse(line) } catch (_e) { return this.fault("Malformed audio service response") }
    if (!isObject(msg) || msg.version !== VERSION) return this.fault("Audio service protocol mismatch")
    if (own(msg, "event")) {
      if (!this.negotiated || own(msg, "id") || own(msg, "result") || own(msg, "error")
          || typeof msg.event !== "string" || !isObject(msg.data))
        return this.fault("Invalid audio service event")
      return this.event(msg.event, msg.data)
    }
    if (typeof msg.id !== "string" || own(msg, "result") === own(msg, "error")
        || (own(msg, "error") && (!isObject(msg.error) || typeof msg.error.code !== "string"
          || typeof msg.error.message !== "string" || typeof msg.error.outcome !== "string")))
      return this.fault("Invalid audio service reply")
    if (!own(this.pending, msg.id)) return
    const entry = this.pending[msg.id]
    delete this.pending[msg.id]
    this.pendingCount--
    this.callback(entry.callback, own(msg, "result") ? msg.result : null, msg.error || null)
    if (this.connected && this.ready && this.options.capacity) this.callback(this.options.capacity)
  }
  event(name, data) {
    if (name === "snapshot.begin") {
      if (this.snapshot || !isInteger(data.bytes) || data.bytes < 2 || data.bytes > MAX_SNAPSHOT
          || !isInteger(data.parts) || data.parts < 1 || data.parts > 256)
        return this.fault("Invalid audio state snapshot")
      this.snapshot = { bytes: data.bytes, parts: data.parts, next: 0, chunks: [], size: 0, deadline: this.now() + 10000 }
    } else if (name === "snapshot.part") {
      const s = this.snapshot
      if (!s || data.index !== s.next || s.next >= s.parts || typeof data.text !== "string"
          || RE_NON_ASCII.test(data.text) || s.size + data.text.length > s.bytes)
        return this.fault("Incomplete audio state snapshot")
      s.chunks.push(data.text)
      s.size += data.text.length
      s.next++
    } else if (name === "snapshot.end") {
      const c = this.snapshot
      this.snapshot = null
      if (!c || c.next !== c.parts || c.size !== c.bytes) return this.fault("Incomplete audio state snapshot")
      let state
      try { state = JSON.parse(c.chunks.join("")) } catch (_e) { return this.fault("Malformed audio state snapshot") }
      if (!isObject(state) || state.epoch !== this.info.epoch || typeof state.revision !== "string")
        return this.fault("Stale audio service snapshot")
      const cid = this.connectionId
      if (this.options.state) this.options.state(state)
      if (this.connectionId !== cid || !this.connected) return
      this.initialSnapshotDeadline = 0
      const wasReady = this.ready
      this.ready = true
      if (!wasReady && this.options.ready) this.options.ready(true, this.info)
    } else this.fault("Unsupported audio service event")
  }
  tick() {
    const now = this.now()
    if ((this.initialSnapshotDeadline && now >= this.initialSnapshotDeadline)
        || (this.frameDeadline && now >= this.frameDeadline)
        || (this.snapshot && now >= this.snapshot.deadline))
      return this.fault("Audio service snapshot timed out")
    const expired = []
    for (const id in this.pending) {
      if (now < this.pending[id].deadline) continue
      expired.push(this.pending[id])
      delete this.pending[id]
      this.pendingCount--
    }
    if (!expired.length) return this.scheduleDeadline(true)
    this.connected = this.negotiated = this.ready = false
    this.info = null
    this.connectionId++
    if (this.options.ready) this.options.ready(false, null)
    for (const item of expired)
      this.callback(item.callback, null, failure("timeout", "Audio command timed out; refreshing state", item.mutating))
    this.fault("Audio command timed out; refreshing state")
    this.scheduleDeadline(true)
  }
}

if (typeof module !== "undefined") module.exports = { Client, utf8Length, MAX_FRAME }
