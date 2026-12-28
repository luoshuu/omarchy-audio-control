#!/usr/bin/env node
'use strict'

// Property-based regression suite encoding historical JS/QML bug fixes.
// Uses a zero-dependency seeded PRNG, composable generators, and a minimal
// counterexample shrinker. Override seed via BUG_PROP_SEED=<uint32>.

const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const vm = require('node:vm')

const ROOT = path.resolve(__dirname, '..')
const Model = require(path.join(ROOT, 'qml/core/Model.js'))
const Protocol = require(path.join(ROOT, 'qml/core/AudioProtocol.js'))

// ---------------------------------------------------------------------------
// Seeded PRNG, generators, and minimal-counterexample shrinker
// ---------------------------------------------------------------------------

const BASE_SEED = (() => {
  const env = process.env.BUG_PROP_SEED
  if (env && /^\d+$/.test(env)) return Number(env) >>> 0
  return 0x5eed0904
})()

class Rng {
  constructor(seed) {
    this.state = (BASE_SEED ^ Math.imul(seed >>> 0, 0x9e3779b1)) >>> 0
  }
  nextU32() {
    this.state = (this.state + 0x6d2b79f5) >>> 0
    let t = Math.imul(this.state ^ (this.state >>> 15), 1 | this.state)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return (t ^ (t >>> 14)) >>> 0
  }
  float() {
    return this.nextU32() / 0x100000000
  }
  bool() {
    return (this.nextU32() & 1) === 1
  }
  int(min, max) {
    if (max <= min) return min
    return min + (this.nextU32() % (max - min + 1))
  }
  range(low, high) {
    return low + this.float() * (high - low)
  }
  pick(items) {
    return items[this.nextU32() % items.length]
  }
  hex(len, upper = false) {
    const chars = upper ? '0123456789ABCDEF' : '0123456789abcdef'
    let out = ''
    for (let i = 0; i < len; i++) out += chars[this.nextU32() % 16]
    return out
  }
  alpha(min, max) {
    const chars = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ'
    const len = this.int(min, max)
    let out = ''
    for (let i = 0; i < len; i++) out += chars[this.nextU32() % chars.length]
    return out
  }
  ident(min, max) {
    const chars = 'abcdefghijklmnopqrstuvwxyz0123456789_.-:'
    const len = this.int(min, max)
    let out = ''
    for (let i = 0; i < len; i++) out += chars[this.nextU32() % chars.length]
    return out
  }
  dirtyText(maxPieces) {
    const pieces = [
      'a', 'Z', '0', ' ', '  ', '\t', '\n', '\r', '\x00', '\x1f', '\x7f',
      '\u200e', '\u200f', '\u202a', '\u202e', '\u2066', '\u2069',
      '<', '>', '&', '"', '--flag', '../', 'é', '🎧', '日本語'
    ]
    const n = this.int(0, maxPieces)
    let out = ''
    for (let i = 0; i < n; i++) out += this.pick(pieces)
    return out
  }
}

function shrinkValue(value) {
  if (typeof value === 'boolean') {
    return value ? [false] : []
  }
  if (typeof value === 'number') {
    if (!Number.isFinite(value) || value === 0) return []
    const out = [0]
    if (value < 0) out.push(-value)
    const half = Number.isInteger(value) ? Math.trunc(value / 2) : value / 2
    if (half !== 0 && half !== value) out.push(half)
    if (Number.isInteger(value)) {
      const toward = value > 0 ? value - 1 : value + 1
      if (toward !== 0 && toward !== half) out.push(toward)
    }
    return out
  }
  if (typeof value === 'string') {
    const chars = Array.from(value)
    if (chars.length === 0) return []
    const out = ['']
    if (chars.length > 1) {
      const mid = Math.floor(chars.length / 2)
      out.push(chars.slice(0, mid).join(''), chars.slice(mid).join(''))
      for (let i = 0; i < Math.min(chars.length, 8); i++) {
        out.push(chars.slice(0, i).concat(chars.slice(i + 1)).join(''))
      }
    }
    return out
  }
  if (Array.isArray(value)) {
    if (value.length === 0) return []
    const out = [[]]
    if (value.length > 1) {
      const mid = Math.floor(value.length / 2)
      out.push(value.slice(0, mid), value.slice(mid))
    }
    for (let i = 0; i < Math.min(value.length, 10); i++) {
      out.push(value.slice(0, i).concat(value.slice(i + 1)))
    }
    for (let i = 0; i < Math.min(value.length, 6); i++) {
      for (const s of shrinkValue(value[i]).slice(0, 8)) {
        const copy = value.slice()
        copy[i] = s
        out.push(copy)
      }
    }
    return out
  }
  if (value && typeof value === 'object' && Object.getPrototypeOf(value) === Object.prototype) {
    const out = []
    for (const key of Object.keys(value)) {
      for (const s of shrinkValue(value[key]).slice(0, 12)) {
        out.push({...value, [key]: s })
      }
    }
    return out
  }
  return []
}

function shrinkCounterexample(initial, initialError, predicate, options = {}) {
  const customShrink = typeof options.shrink === 'function' ? options.shrink : null
  const domain = typeof options.domain === 'function' ? options.domain : null
  let best = initial
  let bestErr = initialError
  let steps = 0
  while (steps < 128) {
    let improved = false
    const candidates = customShrink ? customShrink(best) : shrinkValue(best)
    for (const candidate of candidates) {
      if (domain && !domain(candidate)) continue
      try {
        predicate(candidate)
      } catch (err) {
        best = candidate
        bestErr = err
        steps++
        improved = true
        break
      }
    }
    if (!improved) break
  }
  return { minimal: best, error: bestErr, steps }
}

let passedProperties = 0
let totalCases = 0

function checkProperty(name, seed, cases, generate, predicate, options = {}) {
  const rng = new Rng(seed)
  for (let i = 0; i < cases; i++) {
    const input = generate(rng)
    try {
      predicate(input)
    } catch (err) {
      const { minimal, error, steps } = shrinkCounterexample(input, err, predicate, options)
      const fmt = v => {
        try { return JSON.stringify(v) } catch { return String(v) }
      }
      throw new Error(
        `Property '${name}' failed on case ${i}/${cases} (seed=${seed}, shrinkSteps=${steps})\n` +
        `Error: ${error && error.message ? error.message : error}\n` +
        `Minimal counterexample: ${fmt(minimal)}\n` +
        `Original failing input: ${fmt(input)}`
      )
    }
  }
  passedProperties++
  totalCases += cases
}

// ---------------------------------------------------------------------------
// 1. Shrinker self-check
// ---------------------------------------------------------------------------

{
  const rng = new Rng(1)
  for (let i = 0; i < 64; i++) {
    const len = rng.int(4, 20)
    const arr = Array.from({ length: len }, () => rng.int(0, 40))
    arr[rng.int(0, len - 1)] = rng.int(50, 200)
    const input = { arr, flag: true, noise: rng.alpha(5, 15) }
    const { minimal, steps } = shrinkCounterexample(input, new Error('fail'), candidate => {
      if (candidate.arr.some(x => x >= 50)) throw new Error('found >= 50')
    })
    assert(steps > 0, 'shrinker must reduce failing cases')
    assert.deepEqual(minimal.arr, [50])
    assert.equal(minimal.flag, false)
    assert.equal(minimal.noise, '')
  }
  // Verify domain-preserving shrinking keeps max > min (never shrinking max to 0 when min is 0).
  const sliderRes = shrinkCounterexample(
    { min: 0, max: 100 },
    new Error('forced'),
    c => {
      assert(c.max > c.min, `shrink violated max > min: ${JSON.stringify(c)}`)
      throw new Error('forced')
    },
    { domain: c => c.max > c.min && c.max >= 1 }
  )
  assert(sliderRes.steps > 0 && sliderRes.minimal.min === 0 && sliderRes.minimal.max === 1)
  passedProperties++
  totalCases += 64
}

// ---------------------------------------------------------------------------
// 2. audioMeterLevel reapplies channel volumes & respects bounds
// ---------------------------------------------------------------------------

checkProperty('prop_audio_meter_level_reapplies_channel_volumes_and_bounds', 2, 256, rng => {
  const pLen = rng.pick([0, 1, 2, 4, 8, 64, 65, 70])
  const vLen = rng.bool() ? pLen : rng.pick([0, 1, 2, 3, 65])
  const val = () => {
    const kind = rng.int(0, 8)
    if (kind === 0) return NaN
    if (kind === 1) return Infinity
    if (kind === 2) return -rng.range(0.01, 2)
    return rng.range(0, 1.8)
  }
  return {
    peaks: Array.from({ length: pLen }, val),
    volumes: Array.from({ length: vLen }, val),
    peak: val(),
    volume: val(),
    muted: rng.bool()
  }
}, c => {
  const got = Model.audioMeterLevel(c.peaks, c.volumes, c.peak, c.volume, c.muted)
  assert(Number.isFinite(got) && got >= 0 && got <= 1, `out of range: ${got}`)
  if (c.muted) {
    assert.equal(got, 0)
    return
  }
  const clean = x => (Number.isFinite(x) && x > 0 ? x : 0)
  let expected = 0
  if (c.peaks.length > 0 && c.peaks.length <= 64 && c.peaks.length === c.volumes.length) {
    for (let i = 0; i < c.peaks.length; i++) {
      expected = Math.max(expected, clean(c.peaks[i]) * clean(c.volumes[i]))
    }
  } else {
    expected = clean(c.peak) * clean(c.volume)
  }
  expected = Math.max(0, Math.min(1, expected))
  assert(Math.abs(got - expected) < 1e-12, `got ${got} vs expected ${expected}`)
})

// ---------------------------------------------------------------------------
// 3. Internal audio node exclusion is case-insensitive
// ---------------------------------------------------------------------------

checkProperty('prop_internal_audio_node_case_insensitive_exclusion', 3, 256, rng => {
  const scrambleCase = s => Array.from(s).map(ch => (rng.bool() ? ch.toUpperCase() : ch.toLowerCase())).join('')
  const base = rng.pick([
    'quickshell',
    'omarchy_audio_test_' + rng.alpha(2, 6),
    'omarchy_speaker_tuning_' + rng.alpha(2, 6),
    'omarchy_audio_group_' + rng.hex(16),
    'output.omarchy_audio_group_' + rng.hex(16)
  ])
  return {
    internalName: (rng.bool() ? '  ' : '') + scrambleCase(base) + (rng.bool() ? ' ' : ''),
    externalName: 'app_' + rng.alpha(3, 12),
    taggedExternal: rng.bool()
  }
}, c => {
  assert.equal(Model.isInternalAudioNode(c.internalName, {}), true)
  assert.equal(
    Model.isInternalAudioNode(c.externalName, c.taggedExternal ? { 'application.id': 'ssupt.audio-control' } : {}),
    c.taggedExternal
  )
  const classified = Model.classifyAudioNodes([
    { name: c.internalName.trim(), isStream: true, isSink: true, ready: true, audio: {}, properties: {} },
    { name: c.internalName.trim(), isStream: false, isSink: false, ready: true, audio: {}, properties: {} },
    { name: c.externalName, isStream: true, isSink: true, ready: true, audio: {},
      properties: c.taggedExternal ? { 'application.id': 'ssupt.audio-control' } : {} }
  ])
  assert.equal(classified.sources.length, 0)
  assert.equal(classified.playbackStreams.length, c.taggedExternal ? 0 : 1)
}, {
  domain: c => /^(?:quickshell$|omarchy_audio_test_|omarchy_speaker_tuning_|omarchy_audio_group_|output\.omarchy_audio_group_)/i.test(c.internalName.trim()) &&
    /^app_[A-Za-z]+$/.test(c.externalName)
})

// ---------------------------------------------------------------------------
// 4. Route options apply custom device aliases & omit duplicates
// ---------------------------------------------------------------------------

checkProperty('prop_route_options_apply_custom_alias_labeler', 4, 256, rng => {
  const count = rng.int(0, 12)
  const devices = []
  const aliases = {}
  for (let i = 0; i < count; i++) {
    const serial = rng.int(0, 4) === 0 ? '100' : String(101 + i)
    const name = 'dev_' + i
    const alias = 'Alias_' + rng.alpha(3, 8)
    aliases[name] = alias
    devices.push({ name, nickname: 'Raw_' + i, ready: true, properties: { 'object.serial': serial } })
  }
  const hiddenDefault = rng.bool()
  const defDevice = hiddenDefault
    ? { name: 'hidden_def', nickname: 'Hidden', ready: true, properties: { 'object.serial': '999' } }
    : (devices[0] || null)
  return { devices, aliases, defDevice, recording: rng.bool() }
}, c => {
  const labelFor = n => c.aliases[n.name] || Model.nodeLabel(n)
  const opts = c.recording
    ? Model.recordingInputOptions(c.devices, c.defDevice, labelFor)
    : Model.streamOutputOptions(c.devices, c.defDevice, labelFor)

  const counts = new Map()
  for (const d of c.devices) {
    const s = d.properties['object.serial']
    counts.set(s, (counts.get(s) || 0) + 1)
  }
  assert(opts.length <= 513)
  for (const opt of opts) {
    const parsed = Model.parseStreamOutputOption(opt.value)
    assert(parsed.mode === 'default' || parsed.mode === 'override')
    if (parsed.mode === 'override') {
      assert.equal(counts.get(parsed.sink), 1, 'duplicate serial must not appear as override')
      const dev = c.devices.find(d => d.properties['object.serial'] === parsed.sink)
      assert.equal(opt.label, 'Always use ' + c.aliases[dev.name], 'alias labeler was bypassed')
    } else {
      assert((counts.get(parsed.sink) || 0) <= 1, 'duplicated default serial must not offer follow-default')
    }
  }
}, {
  shrink: c => {
    const out = []
    if (c.recording) out.push({...c, recording: false })
    const rebuildForDevices = nextDevices => {
      const nextAliases = {}
      for (const d of nextDevices) nextAliases[d.name] = c.aliases[d.name]
      const isHidden = c.defDevice && c.defDevice.name === 'hidden_def'
      const nextDef = isHidden ? c.defDevice : (nextDevices[0] || null)
      return {...c, devices: nextDevices, aliases: nextAliases, defDevice: nextDef }
    }
    if (c.devices.length > 0) {
      out.push(rebuildForDevices([]))
      if (c.devices.length > 1) {
        const mid = Math.floor(c.devices.length / 2)
        out.push(rebuildForDevices(c.devices.slice(0, mid)))
        out.push(rebuildForDevices(c.devices.slice(mid)))
      }
      for (let i = 0; i < Math.min(c.devices.length, 10); i++) {
        out.push(rebuildForDevices(c.devices.slice(0, i).concat(c.devices.slice(i + 1))))
      }
    }
    if (c.defDevice !== null) {
      if (c.defDevice.name === 'hidden_def' && c.devices.length > 0) {
        out.push({...c, defDevice: c.devices[0] })
      }
      out.push({...c, defDevice: null })
    }
    for (let i = 0; i < Math.min(c.devices.length, 6); i++) {
      const d = c.devices[i]
      const alias = c.aliases[d.name]
      for (const s of shrinkValue(alias).slice(0, 6)) {
        if (s.length > 0 && s.trim() === s) {
          out.push({...c, aliases: {...c.aliases, [d.name]: s } })
        }
      }
      const serial = d.properties['object.serial']
      if (serial !== '100') {
        const updated = {...d, properties: {...d.properties, 'object.serial': '100' } }
        const nextDevices = c.devices.slice()
        nextDevices[i] = updated
        const nextDef = (c.defDevice && c.defDevice.name === d.name) ? updated : c.defDevice
        out.push({...c, devices: nextDevices, defDevice: nextDef })
      }
    }
    return out
  },
  domain: c => {
    if (!Array.isArray(c.devices) || !c.aliases || typeof c.aliases !== 'object') return false
    const seenNames = new Set()
    for (const d of c.devices) {
      if (!d || typeof d.name !== 'string' || d.name.length === 0 || seenNames.has(d.name)) return false
      seenNames.add(d.name)
      const alias = c.aliases[d.name]
      if (typeof alias !== 'string' || alias.length === 0 || alias.trim() !== alias) return false
      const serial = d.properties && d.properties['object.serial']
      if (typeof serial !== 'string' || !/^[1-9]\d*$/.test(serial)) return false
    }
    if (c.defDevice !== null) {
      const def = c.defDevice
      if (!def || typeof def.name !== 'string' || def.name.length === 0) return false
      const defSerial = def.properties && def.properties['object.serial']
      if (typeof defSerial !== 'string' || !/^[1-9]\d*$/.test(defSerial)) return false
      const isHidden = def.name === 'hidden_def' && defSerial === '999'
      const isFirst = c.devices.length > 0 && def.name === c.devices[0].name &&
        defSerial === c.devices[0].properties['object.serial']
      if (!isHidden && !isFirst) return false
    }
    return true
  }
})

// ---------------------------------------------------------------------------
// 5. Prototype pollution & inherited-key immunity
// ---------------------------------------------------------------------------

checkProperty('prop_model_prototype_pollution_immunity', 5, 256, rng => {
  const traps = ['__proto__', 'constructor', 'prototype', 'toString', 'valueOf', 'hasOwnProperty']
  const trapA = rng.pick(traps)
  const trapB = rng.pick(traps)
  const aliasText = 'Safe_' + rng.alpha(2, 8)
  return { trapA, trapB, aliasText }
}, c => {
  const protoKeysBefore = Object.keys(Object.prototype)
  const rawRules = `{"appRules":[{"app":"${c.trapA}","direction":"playback","target":"speakers"},` +
    `{"app":"${c.trapB}","direction":"recording","target":"mic"}],` +
    `"devices":{"aliases":{"${c.trapA}":"${c.aliasText}"},"favorites":["${c.trapA}"]}}`
  const rules = Model.parseAudioRules(rawRules)
  assert.deepEqual(Object.keys(Object.prototype), protoKeysBefore)
  assert.equal(rules.devices.aliases[c.trapA], c.aliasText)
  assert.equal(Model.findAppRule(rules.appRules, 'playback', c.trapA).target, 'speakers')
  assert.equal(Model.friendlyStreamLabel(c.trapA), c.trapA)
  assert.deepEqual(Model.parseAudioOpenRequest(`{"tab":"${c.trapA}"}`), { advanced: false, tab: 0 })
  const sorted = ['other_dev', c.trapA].sort(Model.deviceSortComparator([c.trapA]))
  assert.equal(sorted[0], c.trapA)
}, {
  domain: c => {
    const traps = ['__proto__', 'constructor', 'prototype', 'toString', 'valueOf', 'hasOwnProperty']
    return traps.includes(c.trapA) && traps.includes(c.trapB) && /^[A-Za-z0-9_]+$/.test(c.aliasText)
  }
})

// ---------------------------------------------------------------------------
// 6. Identifier exactness, icon path-traversal guard, diagnostics purity
// ---------------------------------------------------------------------------

checkProperty('prop_model_identifier_and_parser_bounds', 6, 256, rng => ({
  dirty: rng.dirtyText(18),
  longIdent: 'a'.repeat(rng.int(161, 220)),
  traversalIcon: rng.pick(['../../etc/passwd', '../secret', '/usr/bin/sh', 'foo/bar', 'bad icon!']),
  badSerial: 'override:' + '1'.repeat(rng.int(21, 35)),
  rate: rng.range(-1000, 2000000),
  warnings: Array.from({ length: rng.int(1, 40) }, (_, i) => `Warn ${i % 5} ${rng.dirtyText(4)}`)
}), c => {
  const id = Model.sanitizeIdentifier(c.dirty, 160)
  if (id !== '') {
    assert.equal(id, c.dirty, 'sanitizeIdentifier must never silently mutate an identifier')
    assert(!/[\u0000-\u001f\u007f-\u009f\u200e\u200f\u2028-\u202e\u2066-\u2069]/.test(id))
  }
  assert.equal(Model.sanitizeIdentifier(c.longIdent, 160), '')
  assert.equal(Model.streamIconName({ ready: true, properties: { 'application.icon_name': c.traversalIcon } }, [], []), '')
  assert.deepEqual(Model.parseStreamOutputOption(c.badSerial), { mode: '', sink: '' })

  const rawDiag = {
    version: 1,
    healthy: true,
    graph: { available: true, rate: c.rate, quantum: 256, latencyMs: 5, loadPercent: 10, errors: 0 },
    services: [{ name: 'pipewire.service', label: 'PipeWire', active: true, restarts: 0 }],
    devices: [{ direction: 'output', name: 'sink', label: 'Speakers', channels: 2, default: true }],
    routes: [{ direction: 'playback', labels: ['App', 'App', 'Speakers'] }],
    capabilities: { speakerTest: true },
    warnings: c.warnings
  }
  const before = JSON.stringify(rawDiag)
  const norm = Model.normalizeAudioDiagnostics(rawDiag)
  assert.equal(JSON.stringify(rawDiag), before, 'normalizeAudioDiagnostics must not mutate snapshot')
  assert.equal(norm.valid, true)
  assert(norm.value.graph.rate >= 0 && norm.value.graph.rate <= 768000)
  assert(norm.value.warnings.length <= 32)
  assert.deepEqual(norm.value.routes[0].labels, ['App', 'Speakers'])
  assert.deepEqual(Model.normalizeAudioDiagnostics(norm.value), norm, 'normalizeAudioDiagnostics must be idempotent')
}, {
  domain: c => c.longIdent.length > 160 &&
    ['../../etc/passwd', '../secret', '/usr/bin/sh', 'foo/bar', 'bad icon!'].includes(c.traversalIcon) &&
    /^override:1{21,}$/.test(c.badSerial)
})

// ---------------------------------------------------------------------------
// 7. Vanished/throwing QObject proxy safety
// ---------------------------------------------------------------------------

checkProperty('prop_model_vanished_qobject_exception_safety', 7, 256, rng => {
  const props = ['ready', 'name', 'id', 'isSink', 'isStream', 'properties', 'audio', 'description', 'nickname']
  const throwing = props.filter(() => rng.bool())
  if (throwing.length === 0) throwing.push(rng.pick(props))
  return { throwing, healthyCount: rng.int(0, 4) }
}, c => {
  const vanished = {}
  for (const p of c.throwing) {
    Object.defineProperty(vanished, p, { get() { throw new Error('QObject destroyed') } })
  }
  const healthy = Array.from({ length: c.healthyCount }, (_, i) => ({
    id: i + 10,
    name: `alsa_output.ok_${i}`,
    isSink: true,
    isStream: false,
    ready: true,
    audio: { volume: 0.5, muted: false },
    properties: { 'object.serial': String(100 + i), 'application.name': `App${i}` }
  }))
  assert.equal(typeof Model.nodeName(vanished), 'string')
  assert.equal(typeof Model.nodeObjectId(vanished), 'string')
  assert.equal(typeof Model.nodeSerial(vanished), 'string')
  assert.equal(typeof Model.nodeLabel(vanished), 'string')
  const classified = Model.classifyAudioNodes([vanished,...healthy, vanished])
  assert.equal(classified.sinks.length, c.healthyCount)
  assert.doesNotThrow(() => Model.availableRuleApplicationLabels([vanished], [vanished], []))
}, {
  domain: c => {
    const props = ['ready', 'name', 'id', 'isSink', 'isStream', 'properties', 'audio', 'description', 'nickname']
    return Array.isArray(c.throwing) && c.throwing.length > 0 &&
      c.throwing.every(p => props.includes(p)) &&
      new Set(c.throwing).size === c.throwing.length &&
      Number.isInteger(c.healthyCount) && c.healthyCount >= 0
  }
})

// ---------------------------------------------------------------------------
// 8. Duplicate identity disambiguation & output group fallback
// ---------------------------------------------------------------------------

checkProperty('prop_model_duplicate_identity_disambiguation', 8, 256, rng => {
  const members = Array.from({ length: rng.int(2, 6) }, (_, i) => `alsa_output.m${i}`)
  const live = []
  for (const m of members) {
    const copies = rng.int(0, 2)
    for (let k = 0; k < copies; k++) live.push(m)
  }
  const directId = rng.int(1, 100)
  const propId = rng.bool() ? directId : directId + 1
  return { members, live, directId, propId }
}, c => {
  // nodeObjectId must fail closed when direct id and properties['object.id'] conflict.
  const idGot = Model.nodeObjectId({
    id: c.directId,
    ready: true,
    properties: { 'object.id': String(c.propId) }
  })
  assert.equal(idGot, c.directId === c.propId ? String(c.directId) : '')

  // outputGroupFallbackMember must pick the first member appearing EXACTLY ONCE in live.
  const counts = new Map()
  for (const name of c.live) counts.set(name, (counts.get(name) || 0) + 1)
  const expected = c.members.find(m => counts.get(m) === 1) || ''
  assert.equal(Model.outputGroupFallbackMember({ members: c.members }, c.live), expected)

  // preferredAudioNodeName refuses duplicated saved or live names.
  const nodes = c.live.map(name => ({ name }))
  const saved = c.members[0]
  const liveNode = { name: c.members[1] }
  const gotPref = Model.preferredAudioNodeName({ defaults: { output: saved } }, 'output', liveNode, nodes)
  if ((counts.get(saved) || 0) === 1) {
    assert.equal(gotPref, saved)
  } else if ((counts.get(liveNode.name) || 0) <= 1) {
    assert.equal(gotPref, liveNode.name)
  } else {
    assert.equal(gotPref, '')
  }
}, {
  domain: c => Array.isArray(c.members) && c.members.length >= 2 &&
    c.members.every(m => typeof m === 'string' && m.length > 0 &&
      Model.sanitizeIdentifier(m, 160) === m && !Model.isOutputGroupSink(m)) &&
    new Set(c.members).size === c.members.length &&
    Array.isArray(c.live) &&
    c.live.every(m => typeof m === 'string' && m.length > 0 && Model.sanitizeIdentifier(m, 160) === m) &&
    Number.isInteger(c.directId) && c.directId >= 1 &&
    Number.isInteger(c.propId) && c.propId >= 1
})

// ---------------------------------------------------------------------------
// 9. Managed output group ownership & physical member classification
// ---------------------------------------------------------------------------

checkProperty('prop_managed_output_group_and_member_classification', 9, 256, rng => ({
  id: rng.hex(16),
  hasAppId: rng.bool(),
  matchingGroupId: rng.bool(),
  isVirtual: rng.pick(['true', '1', 'false', '']),
  deviceClass: rng.pick(['', 'filter', 'monitor', 'Audio/Sink']),
  factoryName: rng.pick(['api.alsa.pcm.sink', 'support.null-audio-sink', 'filter-chain']),
  memberVirtual: rng.pick(['', 'false', 'true', '1'])
}), c => {
  const sinkName = 'omarchy_audio_group_' + c.id
  const groupNode = {
    name: sinkName,
    isStream: true,
    isSink: true,
    ready: true,
    properties: {
      'application.id': c.hasAppId ? 'ssupt.audio-control' : 'untrusted.app',
      'omarchy.audio.group.id': c.matchingGroupId
        ? c.id
        : (c.id === '0000000000000000' ? '1111111111111111' : '0000000000000000'),
      'node.virtual': c.isVirtual
    }
  }
  const expectedManaged = c.hasAppId && c.matchingGroupId && (c.isVirtual === 'true' || c.isVirtual === '1')
  assert.equal(Model.isManagedOutputGroupSink(groupNode), expectedManaged)
  const classified = Model.classifyAudioNodes([groupNode])
  assert.equal(classified.sinks.length, expectedManaged ? 1 : 0)

  const candidate = {
    name: 'alsa_output.member',
    ready: true,
    isSink: true,
    isStream: false,
    properties: {
      'node.virtual': c.memberVirtual,
      'device.class': c.deviceClass,
      'factory.name': c.factoryName
    }
  }
  const expectedMember = c.memberVirtual !== 'true' && c.memberVirtual !== '1' &&
    c.deviceClass !== 'filter' && c.deviceClass !== 'monitor' &&
    c.factoryName === 'api.alsa.pcm.sink'
  assert.equal(Model.isOutputGroupMemberSink(candidate), expectedMember)
}, {
  domain: c => /^[0-9a-f]{16}$/.test(c.id) &&
    ['true', '1', 'false', ''].includes(c.isVirtual) &&
    ['', 'filter', 'monitor', 'Audio/Sink'].includes(c.deviceClass) &&
    ['api.alsa.pcm.sink', 'support.null-audio-sink', 'filter-chain'].includes(c.factoryName) &&
    ['', 'false', 'true', '1'].includes(c.memberVirtual)
})

// ---------------------------------------------------------------------------
// 10. inputPeakSupported for null-audio-sink and AUX-only / quoted AUX sources
// ---------------------------------------------------------------------------

checkProperty('prop_input_peak_supported_null_sink_and_aux_positions', 10, 256, rng => {
  const isNullSink = rng.int(0, 5) === 0
  const posCount = rng.int(0, 6)
  const tokens = []
  for (let i = 0; i < posCount; i++) {
    if (rng.int(0, 3) !== 0) {
      const prefix = rng.pick(['AUX', 'aux', 'Aux'])
      tokens.push(prefix + rng.int(0, 15))
    } else {
      tokens.push(rng.pick(['MONO', 'FL', 'FR', 'FC', 'RL', 'RR']))
    }
  }
  const style = rng.int(0, 4) // 0=bare brackets, 1=comma, 2=json array, 3=quoted space, 4=empty
  return { isNullSink, tokens, style }
}, c => {
  let rawPos = ''
  if (c.tokens.length > 0) {
    if (c.style === 0) rawPos = '[ ' + c.tokens.join(' ') + ' ]'
    else if (c.style === 1) rawPos = c.tokens.join(',')
    else if (c.style === 2) rawPos = JSON.stringify(c.tokens)
    else if (c.style === 3) rawPos = '[ ' + c.tokens.map(t => JSON.stringify(t)).join(' ') + ' ]'
    else rawPos = ''
  }
  const node = {
    ready: true,
    properties: {
      'factory.name': c.isNullSink ? 'support.null-audio-sink' : 'api.alsa.pcm.source',
      'audio.position': rawPos
    }
  }
  const allAux = rawPos !== '' && c.tokens.length > 0 && c.tokens.every(t => /^AUX\d+$/i.test(t))
  const expected = !c.isNullSink && !allAux
  assert.equal(Model.inputPeakSupported(node), expected, `pos=${rawPos} null=${c.isNullSink}`)
}, {
  domain: c => Array.isArray(c.tokens) &&
    c.tokens.every(t => typeof t === 'string' && /^(?:AUX\d+|MONO|FL|FR|FC|RL|RR)$/i.test(t)) &&
    Number.isInteger(c.style) && c.style >= 0 && c.style <= 4
})

// ---------------------------------------------------------------------------
// 11. Monitors, sink captures and passive filters must not hide real recorders.
// ---------------------------------------------------------------------------

checkProperty('prop_microphone_recording_streams_excludes_monitors_and_sink_captures', 11, 256, rng => {
  const n = rng.int(0, 12)
  return Array.from({ length: n }, (_, i) => ({
    name: `rec_${i}`,
    app: rng.pick(['Firefox', 'firefox', 'Discord', 'OBS', 'cava']),
    streamMonitor: rng.pick(['', 'false', '0', 'true', '1']),
    mediaCategory: rng.pick(['', 'Capture', 'Monitor']),
    captureSink: rng.pick(['', 'false', '0', 'true', '1']),
    filter: rng.pick(['none', 'passive', 'active', 'unrelated']),
    group: `filter-chain-${rng.int(1, 999999)}-${rng.int(1, 999)}`
  }))
}, items => {
  const streams = items.map(it => ({
    name: it.name,
    isStream: true,
    isSink: false,
    ready: true,
    audio: {},
    properties: {
      'application.name': it.app,
      'media.class': 'Stream/Input/Audio',
      'node.link-group': it.filter === 'none' ? '' : it.group,
      'node.group': it.filter === 'unrelated' ? 'chat' : it.group,
      'node.passive': it.filter !== 'active',
      'node.virtual': '1',
      'stream.monitor': it.streamMonitor,
      'media.category': it.mediaCategory,
      'stream.capture.sink': it.captureSink
    }
  }))
  const filtered = Model.microphoneRecordingStreams(streams)
  const expectedNames = items
   .filter(it =>
      it.filter !== 'passive' &&
      it.streamMonitor !== 'true' && it.streamMonitor !== '1' &&
      it.mediaCategory !== 'Monitor' &&
      it.captureSink !== 'true' && it.captureSink !== '1')
   .map(it => it.name)
  assert.deepEqual(filtered.map(n => n.name), expectedNames)

  const labels = Model.uniqueRecordingStreamLabels(filtered)
  const lowerKeys = labels.map(l => l.toLowerCase())
  assert.equal(new Set(lowerKeys).size, lowerKeys.length, 'labels must be case-insensitively unique')
}, {
  domain: items => {
    const apps = ['Firefox', 'firefox', 'Discord', 'OBS', 'cava']
    const boolFlags = ['', 'false', '0', 'true', '1']
    const categories = ['', 'Capture', 'Monitor']
    return Array.isArray(items) && items.every(it =>
      it && typeof it.name === 'string' && it.name.length > 0 &&
      apps.includes(it.app) &&
      ['none', 'passive', 'active', 'unrelated'].includes(it.filter) &&
      /^filter-chain-\d+-\d+$/.test(it.group) &&
      boolFlags.includes(it.streamMonitor) &&
      categories.includes(it.mediaCategory) &&
      boolFlags.includes(it.captureSink)
    )
  }
})

// ---------------------------------------------------------------------------
// 12. Multi-port UCM device labels
// ---------------------------------------------------------------------------

checkProperty('prop_multi_port_ucm_device_labels', 12, 256, rng => {
  const card = 'Card ' + rng.alpha(3, 10)
  const ucm = rng.bool()
  const sameNick = rng.bool()
  const samePort = rng.bool()
  const nick = sameNick ? card : 'PortNick ' + rng.alpha(2, 8)
  const port = samePort ? nick : 'Input ' + rng.int(1, 8) + ' Line'
  return { card, ucm, nick, port }
}, c => {
  const node = {
    name: 'alsa_input.usb-test',
    ready: true,
    properties: {
      'node.nick': c.nick,
      'alsa.card_name': c.card,
      'api.alsa.open.ucm': c.ucm ? 'true' : 'false',
      'device.profile.description': c.port
    }
  }
  const got = Model.nodeLabel(node)
  const expected = (c.ucm && c.nick === c.card && c.port !== c.nick)
    ? `${c.nick} · ${c.port}`
    : c.nick
  assert.equal(got, expected)
}, {
  domain: c => {
    const cleanLabel = s => typeof s === 'string' && s.length > 0 &&
      s.trim() === s && !/ {2,}/.test(s) && !/\s+(?:Output|Input)$/i.test(s)
    return cleanLabel(c.card) && cleanLabel(c.nick) && cleanLabel(c.port)
  }
})

// ---------------------------------------------------------------------------
// 13. Card profile options (UCM & ACP) and Bluetooth codec profile labels
//     & bounds
// ---------------------------------------------------------------------------

checkProperty('prop_card_profile_options_and_bluetooth_labels', 13, 256, rng => {
  const bluetooth = rng.bool()
  const n = rng.int(0, 90)
  const profiles = Array.from({ length: n }, (_, i) => {
    const kind = rng.int(0, 5)
    if (kind === 0) return { value: 'off', label: 'Off', sinks: 0, sources: 0 }
    if (kind === 1) return { value: `a2dp-${i}`, label: 'High Fidelity Playback (codec AAC)', sinks: 1, sources: 0 }
    if (kind === 2) return { value: `hfp-${i}`, label: 'Headset Head Unit (codec mSBC)', sinks: 1, sources: 1 }
    if (kind === 3) return { value: `ldac-${i}`, label: 'High Fidelity Playback (codec LDAC)', sinks: 1, sources: 0 }
    if (kind === 4) return { value: `hifi-ucm-${i}`, label: `HiFi (Mic1, Mic2, Speaker)\u202e\n`, sinks: 1, sources: 2 }
    return { value: `hdmi-ucm-${i}`, label: 'HiFi (HDMI1, HDMI2)', sinks: 2, sources: 0 }
  })
  return { bluetooth, profiles }
}, c => {
  const card = { name: 'card_0', bluetooth: c.bluetooth, profiles: c.profiles }
  const options = Model.audioProfileOptions(card)
  assert.equal(options.length, Math.min(c.profiles.length, 64))
  const byBt = Model.audioCardsByBluetooth([card], c.bluetooth)
  const byOther = Model.audioCardsByBluetooth([card], !c.bluetooth)
  assert.equal(byBt.length, 1)
  assert.equal(byOther.length, 0)
  for (let i = 0; i < options.length; i++) {
    const raw = c.profiles[i]
    assert(!/[\u0000-\u001f\u007f-\u009f\u202e]/.test(options[i].label), 'profile label retained control/bidi char')
    if (raw.value === 'off') {
      assert.equal(options[i].label, 'Off')
    } else if (c.bluetooth && raw.sources > 0) {
      assert(options[i].label.startsWith('Headset ('))
      assert(options[i].label.includes('microphone'))
      if (/msbc/i.test(raw.label)) assert(options[i].label.includes('mSBC'))
    } else if (c.bluetooth && raw.sinks > 0) {
      assert(options[i].label.startsWith('High fidelity ('))
      assert(options[i].label.includes('no microphone'))
    } else if (!c.bluetooth) {
      assert(options[i].label.length > 0 && options[i].label.length <= 160)
      if (raw.value.startsWith('hifi-ucm-')) {
        assert.equal(options[i].label, 'HiFi (Mic1, Mic2, Speaker)')
      }
    }
  }
}, {
  domain: c => Array.isArray(c.profiles) && c.profiles.every(p => {
    if (!p || typeof p.value !== 'string' || p.value.length === 0) return false
    if (typeof p.label !== 'string' || p.label.trim().length === 0) return false
    if (!Number.isInteger(p.sinks) || p.sinks < 0 || !Number.isInteger(p.sources) || p.sources < 0) return false
    if (p.value === 'off') return p.label === 'Off' && p.sinks === 0 && p.sources === 0
    if (p.value.startsWith('hifi-ucm-')) return p.label === 'HiFi (Mic1, Mic2, Speaker)\u202e\n'
    if (/msbc/i.test(p.label)) return /codec\s+msbc\)/i.test(p.label)
    return true
  })
})

// ---------------------------------------------------------------------------
// 14. Scoped-host MPRIS active player priority tiers
// ---------------------------------------------------------------------------

checkProperty('prop_mpris_active_player_priority_tiers', 14, 256, rng => {
  const apps = ['Spotify', 'Firefox', 'VLC', 'MPV', 'Rhythmbox']
  const nPlayers = rng.int(0, 10)
  const players = Array.from({ length: nPlayers }, () => ({
    identity: rng.pick(apps),
    isPlaying: rng.bool(),
    canControl: rng.bool(),
    dbusName: rng.bool() ? 'org.mpris.MediaPlayer2.playerctld' : 'org.mpris.MediaPlayer2.real'
  }))
  const nStreams = rng.int(0, 4)
  const streamApps = Array.from({ length: nStreams }, () => rng.pick(apps))
  return { players, streamApps, arrayLike: rng.bool() }
}, c => {
  const streams = c.streamApps.map(app => ({ ready: true, properties: { 'application.name': app } }))
  const playerInput = c.arrayLike
    ? Object.assign({ length: c.players.length }, c.players)
    : c.players
  const streamInput = c.arrayLike
    ? Object.assign({ length: streams.length }, streams)
    : streams

  const got = Model.pickActiveMprisPlayer(playerInput, streamInput)

  const tier = p => {
    const proxy = p.dbusName.includes('playerctld')
    const hasStream = c.streamApps.some(s => Model.streamRepresentsMprisPlayer(s, p.identity))
    if (p.isPlaying && hasStream) return proxy ? 1 : 0
    if (p.isPlaying) return proxy ? 3 : 2
    if (hasStream) return proxy ? 5 : 4
    if (p.canControl) return proxy ? 7 : 6
    return 99
  }
  let expected = null
  let bestTier = 99
  for (const p of c.players) {
    const t = tier(p)
    if (t < bestTier) {
      bestTier = t
      expected = p
    }
  }
  assert.equal(got, expected)
}, {
  shrink: c => {
    const out = shrinkValue(c)
    for (let i = 0; i < Math.min(c.players.length, 6); i++) {
      if (c.players[i].dbusName === 'org.mpris.MediaPlayer2.playerctld') {
        const players = c.players.slice()
        players[i] = {...players[i], dbusName: 'org.mpris.MediaPlayer2.real' }
        out.push({...c, players })
      }
    }
    return out
  },
  domain: c => {
    const apps = ['Spotify', 'Firefox', 'VLC', 'MPV', 'Rhythmbox']
    const buses = ['org.mpris.MediaPlayer2.playerctld', 'org.mpris.MediaPlayer2.real']
    return Array.isArray(c.players) &&
      c.players.every(p => p && apps.includes(p.identity) && buses.includes(p.dbusName)) &&
      Array.isArray(c.streamApps) &&
      c.streamApps.every(a => apps.includes(a))
  }
})

// ---------------------------------------------------------------------------
// 15. outputDefaultNode, outputVolumeNode, and usableInputNode loopback gating
// ---------------------------------------------------------------------------

checkProperty('prop_output_default_volume_and_loopback_input_gating', 15, 256, rng => ({
  selectedIsDummy: rng.bool(),
  sameGen: rng.bool(),
  targetDuplicate: rng.bool(),
  isLoopback: rng.bool(),
  loopbackMatch: rng.int(0, 2) // 0=missing, 1=wrong serial, 2=exact serial
}), c => {
  const dummy = {
    id: 8, name: 'auto_null', ready: true, isSink: true, audio: {},
    properties: { 'object.serial': '800', 'wireplumber.is-fallback': 'true' }
  }
  const dsp = {
    id: 30, name: 'omarchy_speaker_tuning', ready: true, isSink: true, isStream: true, audio: {},
    properties: { 'object.serial': '300', 'media.class': 'Audio/Sink' }
  }
  const hw = {
    id: 40, name: 'alsa_output.hw', ready: true, isSink: true, audio: {},
    properties: { 'object.serial': '400' }
  }
  const nodes = c.targetDuplicate ? [dummy, dsp, hw, hw] : [dummy, dsp, hw]
  const outputs = {
    volume: {
      source: { generation: 'g1', id: 30, serial: '300' },
      target: { generation: c.sameGen ? 'g1' : 'g2', id: 40, serial: '400' }
    }
  }
  const selected = c.selectedIsDummy ? dummy : dsp
  const def = Model.outputDefaultNode(nodes, selected, outputs)
  if (!c.selectedIsDummy) {
    assert.equal(def, dsp)
  } else {
    assert.equal(def, c.sameGen ? dsp : null)
  }
  const vol = Model.outputVolumeNode(nodes, dsp, outputs)
  assert.equal(vol, (c.sameGen && !c.targetDuplicate) ? hw : dsp)

  // usableInputNode bluez5.loopback serial gating
  const mic = {
    id: 55, name: 'bluez_input.earbuds', ready: true, isSink: false, isStream: false,
    audio: { volume: 0.5, muted: false },
    properties: {
      'object.serial': '550',
     ...(c.isLoopback ? { 'bluez5.loopback': 'true' } : {})
    }
  }
  const map = c.loopbackMatch === 2 ? { '55': '550' }
    : (c.loopbackMatch === 1 ? { '55': 'old-serial' } : {})
  assert.equal(Model.usableInputNode(mic, map), !c.isLoopback || c.loopbackMatch === 2)
}, {
  domain: c => Number.isInteger(c.loopbackMatch) && c.loopbackMatch >= 0 && c.loopbackMatch <= 2
})

// ---------------------------------------------------------------------------
// 16. AudioProtocol.js UTF-8 framing, re-entrancy, teardown, and timeouts
// ---------------------------------------------------------------------------

checkProperty('prop_protocol_reentrancy_timeouts_and_framing', 16, 256, rng => ({
  text: rng.dirtyText(20),
  chunkSize: rng.int(1, 23),
  resetStage: rng.int(0, 3), // 0=during hello, 1=during subscribe, 2=fault in snapshot.end, 3=timeout callback write
  capacityThrows: rng.bool(),
  replyCount: rng.int(1, 6)
}), c => {
  // Exact UTF-8 byte length invariant.
  assert.equal(Protocol.utf8Length(c.text), Buffer.byteLength(c.text, 'utf8'))

  let time = 1000
  const sent = [], faults = [], readyEvents = [], results = []
  let failWrite = false
  let callbackSawConnected = null

  const client = new Protocol.Client({
    now: () => time,
    write: frame => {
      if (failWrite) throw new Error('broken pipe')
      sent.push(JSON.parse(frame))
    },
    ready: v => readyEvents.push(v),
    state: () => {
      if (c.resetStage === 2) {
        failWrite = true
        client.request('health', {}, null, { mutating: false })
      }
    },
    capacity: () => {
      if (c.capacityThrows) throw new Error('capacity callback threw')
    },
    fault: msg => faults.push(msg),
    callbackError: () => {}
  })

  const feedAscii = obj => {
    const raw = JSON.stringify(obj)
     .replace(/[^\x00-\x7f]/g, ch => '\\u' + ch.charCodeAt(0).toString(16).padStart(4, '0')) + '\n'
    for (let pos = 0; pos < raw.length; pos += c.chunkSize) {
      client.feed(raw.slice(pos, pos + c.chunkSize))
    }
  }
  const helloInfo = {
    name: 'omarchy-audio-service', protocolVersion: 1, epoch: 'ep', buildId: 'bid',
    transport: 'jsonl-ascii', capabilities: ['state.subscribe', 'node.level'],
    maxFrameBytes: Protocol.MAX_FRAME, maxSnapshotBytes: 8388608
  }

  client.open()
  if (c.resetStage === 0) {
    client.reset({ code: 'disconnected', message: 'closed' })
    assert.equal(faults.length, 0, 'reset during hello must not emit spurious fault')
    return
  }
  feedAscii({ version: 1, id: sent.at(-1).id, result: helloInfo })
  if (c.resetStage === 1) {
    client.reset({ code: 'disconnected', message: 'closed' })
    assert.equal(faults.length, 0, 'reset during state.subscribe must not emit spurious fault')
    return
  }
  feedAscii({ version: 1, id: sent.at(-1).id, result: { subscribed: true } })
  const snap = JSON.stringify({ epoch: 'ep', revision: '1', nodes: [], busy: false })
  feedAscii({ version: 1, event: 'snapshot.begin', data: { bytes: snap.length, parts: 1 } })
  feedAscii({ version: 1, event: 'snapshot.part', data: { index: 0, text: snap } })
  feedAscii({ version: 1, event: 'snapshot.end', data: {} })

  if (c.resetStage === 2) {
    assert.equal(client.connected, false)
    assert.equal(client.ready, false, 're-entrant fault during snapshot.end must not resurrect ready')
    assert.equal(readyEvents.at(-1), false)
    return
  }

  assert.equal(client.ready, true)
  const ids = []
  for (let i = 0; i < c.replyCount; i++) {
    ids.push(client.request('health', {}, (res, err) => results.push({ res, err }), { mutating: false }))
  }
  // Feed all replies in one chunked buffer; throwing capacity callback must not drop later frames.
  let batch = ''
  for (let i = 0; i < ids.length; i++) {
    batch += JSON.stringify({ version: 1, id: ids[i], result: { idx: i } }) + '\n'
    batch += JSON.stringify({ version: 1, id: ids[i], result: { dup: true } }) + '\n'
  }
  batch += '{"version":1,"id":"__proto__","result":{}}\n'
  for (let pos = 0; pos < batch.length; pos += c.chunkSize) {
    client.feed(batch.slice(pos, pos + c.chunkSize))
  }
  assert.equal(results.length, c.replyCount, 'each reply must fire once even if capacity throws')

  // Timeout callback must see connected=false so it cannot write to a hung backend.
  const sentBeforeTimeout = sent.length
  let timeoutErr = null
  client.request('node.level', {}, (_r, err) => {
    timeoutErr = err
    callbackSawConnected = client.connected
    client.request('node.level', {}, null)
  }, { timeout: 500 })
  time += 501
  client.tick()
  assert.equal(callbackSawConnected, false)
  assert.equal(timeoutErr.outcome, 'unknown')
  assert.equal(sent.length, sentBeforeTimeout + 1)
}, {
  domain: c => c.chunkSize >= 1 && c.replyCount >= 1 && c.resetStage >= 0 && c.resetStage <= 3
})

// ---------------------------------------------------------------------------
// Helpers to run real QML methods in Node vm (same technique as test/panel-actions.js)
// ---------------------------------------------------------------------------

const panelSource = fs.readFileSync(path.join(ROOT, 'qml/panels/Panel.qml'), 'utf8')
const advancedSource = fs.readFileSync(path.join(ROOT, 'qml/panels/AdvancedAudio.qml'), 'utf8')
const serviceSource = fs.readFileSync(path.join(ROOT, 'qml/core/Service.qml'), 'utf8')
const micControllerSource = fs.readFileSync(
  path.join(ROOT, 'qml/microphone/AudioMicrophoneTestController.qml'), 'utf8')
const pcmControllerSource = fs.readFileSync(
  path.join(ROOT, 'qml/devices/AudioPcmController.qml'), 'utf8')
const sliderSource = fs.readFileSync(path.join(ROOT, 'qml/components/AudioSlider.qml'), 'utf8')
const panelSectionSource = fs.readFileSync(path.join(ROOT, 'qml/components/AudioPanelSection.qml'), 'utf8')

function loadQmlFunctions(source, ctx) {
  for (const match of source.matchAll(/^  function \w+\([^\n]*\) \{(?:[^\n]*\}|[\s\S]*?^  \})/gm)) {
    vm.runInContext(match[0], ctx)
  }
}

function loadReadonlyProps(source, ctx, specs) {
  for (const [kind, name] of specs) {
    const expression = source.match(
      new RegExp('readonly property ' + kind + ' ' + name + ': ([^\\n]*(?:\\n    [^\\n]*)*)')
    )[1]
    Object.defineProperty(ctx, name, { get: () => vm.runInContext(expression, ctx) })
  }
}

function makeQmlNode(id, mediaClass = 'Audio/Sink') {
  return {
    id,
    name: 'node_' + id,
    isSink: mediaClass === 'Audio/Sink',
    isStream: mediaClass.startsWith('Stream/'),
    ready: true,
    audio: { volume: 0.5, muted: false },
    properties: { 'object.serial': String(id), 'node.name': 'node_' + id, 'media.class': mediaClass }
  }
}

// ---------------------------------------------------------------------------
// 17. Service.qml coalescing, busy retries, PCM non-transactional reads, and
//     transaction tail-dropping
// ---------------------------------------------------------------------------

checkProperty('prop_service_coalescing_and_busy_retry_invariants', 17, 256, rng => ({
  dragSteps: Array.from({ length: rng.int(2, 25) }, () => Math.round(rng.range(0, 100)) / 100),
  doPcmRead: rng.bool(),
  doBadSyncReq: rng.bool(),
  inFlightBusyRetry: rng.bool(),
  interruptWithTx: rng.bool(),
  txMethod: rng.pick(['audio.mute_all', 'scene.apply', 'default.set'])
}), c => {
  const output = makeQmlNode(1)
  const sent = [], acked = []
  const svc = {
    Model, Protocol, ready: false, error: 'PreExistingError', lastLevelError: '',
    snapshot: {}, transactionBusy: false,
    inFlightNodeChanges: {}, pendingNodeChanges: {}, activeTransactions: 0,
    nodeChangeEpoch: 0, resetEpoch: 0, client: null
  }
  svc.root = svc
  vm.createContext(svc)
  loadQmlFunctions(serviceSource, svc)

  const client = new Protocol.Client({
    write: frame => sent.push(JSON.parse(frame)),
    ready: v => { svc.ready = v; if (!v) svc.clearNodeChanges() },
    state: v => { svc.snapshot = v },
    capacity: () => svc.flushNodeChanges(),
    fault: msg => { throw new Error('Protocol fault: ' + msg) }
  })
  svc.client = client
  const reply = (req, result, error = null) => {
    if (!error && req.method === 'node.level') acked.push(req.params.volume)
    const msg = error ? { version: 1, id: req.id, error } : { version: 1, id: req.id, result }
    client.feed(JSON.stringify(msg) + '\n')
  }
  const event = (name, data) => client.feed(JSON.stringify({ version: 1, event: name, data }) + '\n')
  client.open()
  reply(sent.at(-1), {
    name: 'omarchy-audio-service', protocolVersion: 1, epoch: 'e1', buildId: 'b1',
    transport: 'jsonl-ascii', capabilities: ['state.subscribe', 'node.level', 'pcm.read'],
    maxFrameBytes: Protocol.MAX_FRAME, maxSnapshotBytes: 8388608
  })
  reply(sent.at(-1), { subscribed: true })
  const snap = JSON.stringify({
    epoch: 'e1', revision: '1', graphReady: true, generation: 'g1', busy: false,
    nodes: [{ id: 1, serial: '1' }]
  })
  event('snapshot.begin', { bytes: snap.length, parts: 1 })
  event('snapshot.part', { index: 0, text: snap })
  event('snapshot.end', {})
  svc.error = 'PreExistingError'

  const finalVol = c.dragSteps.at(-1)
  for (const v of c.dragSteps) svc.changeNode(output, { volume: v })
  svc.changeNode(output, { volume: finalVol }) // release event

  const inFlight = () => sent.filter(r => r.method === 'node.level' && !r._done)
  assert.equal(inFlight().length, 1, 'drag burst must coalesce to 1 in-flight node.level')

  if (c.doPcmRead) {
    const pcm = {
      Model, service: svc, active: true, available: true, busy: false,
      loading: false, servicePcmBusy: false, saved: {}, probed: {}, pendingResets: []
    }
    pcm.root = pcm
    vm.createContext(pcm)
    loadQmlFunctions(pcmControllerSource, pcm)
    pcm.read()
    reply(sent.at(-1), { overrides: {}, pendingResets: [] })
  }

  if (c.doBadSyncReq) {
    assert.equal(svc.request('INVALID METHOD!', {}, null), '')
  }

  if (c.interruptWithTx) {
    const first = inFlight()[0]
    assert.notEqual(svc.request(c.txMethod, { generation: 'g1' }, null), '')
    const txReq = sent.at(-1)
    assert.equal(Object.keys(svc.pendingNodeChanges).length, 0, 'transaction must clear queued slider tails')
    first._done = true
    reply(
      first,
      c.inFlightBusyRetry ? null : { outcome: 'applied' },
      c.inFlightBusyRetry ? { code: 'busy', message: 'busy', outcome: 'rejected' } : null
    )
    assert.equal(inFlight().length, 0, 'stale slider tail must not flush behind transaction')
    reply(txReq, { outcome: 'applied' })
    assert.equal(svc.activeTransactions, 0)
    assert.equal(inFlight().length, 0, 'pre-transaction busy reply must not re-queue after transaction')
    return
  }

  // Drain with optional initial busy rejection.
  let injectedBusy = false
  while (inFlight().length > 0) {
    const next = inFlight()[0]
    next._done = true
    if (c.inFlightBusyRetry && !injectedBusy) {
      injectedBusy = true
      reply(next, null, { code: 'busy', message: 'Route updating', outcome: 'rejected' })
    } else {
      reply(next, { outcome: 'applied' })
    }
  }
  if (!c.inFlightBusyRetry || c.dragSteps.length >= 2) {
    assert.equal(acked.at(-1), finalVol, 'final released volume must be acknowledged')
  }
  assert.equal(svc.error, 'PreExistingError', 'level replies must not clobber unrelated service errors')
}, {
  domain: c => Array.isArray(c.dragSteps) && c.dragSteps.length >= 2 &&
    c.dragSteps.every(v => Number.isFinite(v) && v >= 0 && v <= 1) &&
    ['audio.mute_all', 'scene.apply', 'default.set'].includes(c.txMethod)
})

// ---------------------------------------------------------------------------
// 18. Panel.qml device selection, compact picker, mic cancel, & notifications
// ---------------------------------------------------------------------------

function makePanelContext() {
  const output = makeQmlNode(1, 'Audio/Sink')
  const output2 = makeQmlNode(11, 'Audio/Sink')
  const input = makeQmlNode(2, 'Audio/Source')
  const input2 = makeQmlNode(12, 'Audio/Source')
  const stream = makeQmlNode(3, 'Stream/Output/Audio')
  const requests = [], levels = []
  const ctx = {
    Model, nodes: [output, output2, input, input2, stream],
    sink: output, volumeSink: output, source: input,
    audioStreams: [stream], recordingStreams: [],
    candidateSinks: [output, output2], candidateSources: [input, input2],
    displayAudioSinks: [output, output2], displayAudioSources: [input, input2],
    displayAudioStreams: [stream], displayRecordingStreams: [],
    preferredOutputName: '', preferredInputName: '',
    compactDevices: false, outputDevicesExpanded: false, inputDevicesExpanded: false,
    cursorActive: false, outputVolumeMaximum: 1, focusSection: 'output', selectedIndex: -1,
    nodeGeneration: 'g', hasOutput: true, hasInput: true, outputMuted: false, inputMuted: false,
    outputVolume: 0.5, inputClipping: false, activeRecordingLabels: [], recordingApplicationCount: 0,
    defaultOutputError: '', defaultInputError: '', streamRouteSetError: '', interactionError: '',
    defaultSetPending: false, masterMutePending: false, pendingStreamRoute: null, streamOutputMenuOpen: false,
    sceneController: { busy: false }, rulesStore: { busy: false, isPlatformHidden() { return false } }, outputGroups: { busy: false },
    interactionErrorTimer: { restart() {}, stop() {} },
    audioService: {
      ready: true, busy: false, transactionBusy: false,
      snapshot: { generation: 'g', master: { hasOutput: true, hasInput: true, anyAudible: true, recordingActive: false, recordingMuted: false } },
      identityForNode(n) { return n && ctx.nodes.includes(n) ? { generation: 'g', id: n.id, serial: String(n.id) } : null },
      request(method, params, callback) { requests.push({ method, params, callback }); return 'req-' + requests.length },
      changeNode(n, patch) { levels.push({ node: n, patch }); return ctx.nodes.includes(n) }
    }
  }
  ctx.root = ctx
  vm.createContext(ctx)
  loadQmlFunctions(panelSource, ctx)
  loadReadonlyProps(panelSource, ctx, [
    ['bool', 'routeMutationBusy'], ['bool', 'directDeviceMutationBusy'], ['bool', 'sceneMutationBusy'],
    ['var', 'masterState'], ['bool', 'activeRecordingMuted'], ['bool', 'anyAudible'],
    ['bool', 'outputDevicesExpandable'], ['bool', 'inputDevicesExpandable'],
    ['bool', 'outputDevicesCollapsed'], ['bool', 'inputDevicesCollapsed'],
    ['var', 'activeOutputRowNode'], ['var', 'activeInputRowNode']
  ])
  return { ctx, output, output2, input, input2, stream, requests, levels }
}

checkProperty('prop_panel_device_selection_and_compact_picker_invariants', 18, 256, rng => ({
  direction: rng.pick(['output', 'input']),
  prevDeparted: rng.bool(),
  levelBusyOnly: rng.bool(),
  txBusy: rng.bool(),
  deviceCount: rng.int(0, 4),
  compact: rng.bool(),
  preExpanded: rng.bool(),
  liveIndex: rng.int(0, 3)
}), c => {
  const { ctx: p, output, input, requests } = makePanelContext()
  const target = c.direction === 'output' ? output : input
  const departed = makeQmlNode(99, c.direction === 'output' ? 'Audio/Sink' : 'Audio/Source')
  const prev = c.prevDeparted ? departed : target
  p.audioService.busy = c.levelBusyOnly
  p.audioService.transactionBusy = c.txBusy
  p.defaultOutputError = 'PersistentSaveErr'

  const ok = p.setDefaultDevice(target, prev, c.direction)
  if (c.txBusy) {
    assert.equal(ok, false)
    assert.equal(requests.length, 0)
    assert(p.interactionError.length > 0, 'txBusy rejection must explain failure')
  } else {
    assert.equal(ok, true, 'level-only busy or departed prev must never block device selection')
    assert.equal(requests.length, 1)
    assert.equal(requests[0].params.previous === null, c.prevDeparted)
    assert.equal(p.setDefaultDevice(target, null, c.direction), false, 'duplicate in-flight must stay guarded')
    requests[0].callback({ outcome: 'applied' }, null)
    assert.equal(p.defaultSetPending, false)
  }

  // Compact picker single-device collapse & live-default precedence.
  const devices = Array.from({ length: c.deviceCount }, (_, i) => makeQmlNode(20 + i, 'Audio/Sink'))
  p.displayAudioSinks = devices
  p.compactDevices = c.compact
  p.outputDevicesExpanded = c.preExpanded
  const live = devices.length > 0 ? devices[c.liveIndex % devices.length] : null
  p.sink = live
  p.preferredOutputName = devices[0] ? devices[0].name : ''

  if (live) {
    assert.equal(p.activeOutputRowNode, live, 'compact picker must display live PipeWire default, not saved pref')
  }
  if (c.compact && devices.length <= 1 && (!live || devices.every(d => d === live))) {
    assert.equal(p.outputDevicesExpandable, false)
    assert.equal(p.outputDevicesCollapsed, devices.length === 1,
      'single-device compact picker must stay collapsed; empty list has no picker row')
    if (c.preExpanded) {
      assert.equal(p.toggleDeviceList('output'), true, 'collapsing a previously expanded list must succeed')
      assert.equal(p.outputDevicesExpanded, false)
    }
    assert.equal(p.toggleDeviceList('output'), false, 're-expanding a non-expandable picker must fail')
    assert.equal(p.outputDevicesExpanded, false)
  }
}, {
  shrink: c => {
    const out = shrinkValue(c)
    if (c.direction === 'input') out.push({...c, direction: 'output' })
    return out
  },
  domain: c => (c.direction === 'output' || c.direction === 'input') &&
    Number.isInteger(c.deviceCount) && c.deviceCount >= 0 &&
    Number.isInteger(c.liveIndex) && c.liveIndex >= 0
})

checkProperty('prop_mic_controller_stop_and_cancel_recovery', 19, 256, rng => ({
  extraCancelClicks: rng.int(0, 5),
  stopFails: rng.bool(),
  startReturnsCancelled: rng.bool()
}), c => {
  const input = makeQmlNode(2, 'Audio/Source')
  const requests = []
  const mic = {
    Model, inputDevice: input, inputDeviceLive: true, sessionActive: true,
    owner: 'mic-prop', pending: false, cancelPending: false, pendingRecord: false,
    localError: '', secondsRemaining: 0, peakMonitor: { peak: 0 },
    service: {
      ready: true,
      snapshot: { microphone: { owner: 'mic-prop', state: 'idle', error: '' } },
      identityForNode: n => (n === input ? { generation: 'g1', id: 2, serial: '2' } : null),
      request: (method, params, callback) => { requests.push({ method, params, callback }); return 'r' + requests.length }
    }
  }
  mic.root = mic
  vm.createContext(mic)
  loadQmlFunctions(micControllerSource, mic)
  loadReadonlyProps(micControllerSource, mic, [
    ['var', 'job'], ['string', 'rawTestState'], ['string', 'testState'],
    ['string', 'error'], ['bool', 'microphoneMuted'], ['bool', 'busy']
  ])

  mic.activate()
  assert.equal(mic.pending, true)
  assert.equal(requests[0].method, 'microphone.start')
  mic.service.snapshot.microphone = { owner: 'mic-prop', state: 'starting', error: '' }

  // Cancel while pending=true must immediately send microphone.stop once.
  mic.activate()
  for (let i = 0; i < c.extraCancelClicks; i++) mic.activate()
  assert.equal(requests.length, 2, 'repeated cancel clicks must not spam microphone.stop')
  assert.equal(requests[1].method, 'microphone.stop')
  assert.equal(mic.testState, 'cancelling')

  if (c.stopFails) {
    requests[1].callback(null, { code: 'busy', message: 'stop failed' })
    assert.equal(mic.cancelPending, false, 'failed stop must recover from cancelling state')
    assert.equal(mic.error, 'stop failed')
  } else {
    requests[1].callback({ stopping: true }, null)
    requests[0].callback(null, c.startReturnsCancelled
      ? { code: 'cancelled', message: 'Cancelled before starting' }
      : { code: 'source_changed', message: 'Disconnected' })
    assert.equal(mic.pending, false)
    assert.equal(mic.error, c.startReturnsCancelled ? '' : 'Disconnected')
  }
}, {
  domain: c => Number.isInteger(c.extraCancelClicks) && c.extraCancelClicks >= 0
})

checkProperty('prop_capture_notifications_privacy_and_dedup', 20, 256, rng => {
  const steps = Array.from({ length: rng.int(1, 8) }, () => {
    const n = rng.int(0, 10)
    return {
      labels: Array.from({ length: n }, () => rng.pick([
        'Firefox', 'Discord', '--app-name=<evil>&"x"',
        'App-' + rng.alpha(2, 6) + '&'.repeat(rng.int(0, 40)) + '<tag>',
        'Zoom'
      ])),
      enabled: rng.bool(),
      available: rng.bool()
    }
  })
  return { steps }
}, c => {
  assert(!panelSource.includes('function observeRecordingApplications('),
    'Panel.qml must not own capture notifications (causes multi-monitor duplicates)')
  const body = serviceSource.match(/  function observeRecordingApplications\(\) \{([\s\S]*?)\n  \}/)
  assert(body, 'Service.qml must define observeRecordingApplications')
  const sent = []
  const ctx = vm.createContext({
    Model, Quickshell: { execDetached: cmd => sent.push(cmd) },
    activeRecordingLabels: [], observedRecordingLabels: ['BaselineApp'],
    captureNotifications: true, notificationsAvailable: true,
    listSnapshot: Model.listSnapshot
  })
  const observe = vm.runInContext('(function() {' + body[1] + '\n})', ctx)

  for (const step of c.steps) {
    const prevCount = sent.length
    const prevObserved = ctx.observedRecordingLabels.slice()
    ctx.captureNotifications = step.enabled
    ctx.notificationsAvailable = step.available
    ctx.activeRecordingLabels = step.labels
    observe()

    const added = Model.addedRecordingStreamLabels(prevObserved, step.labels)
    const shouldNotify = step.enabled && step.available && added.length > 0
    assert.equal(sent.length - prevCount, shouldNotify ? 1 : 0)
    if (shouldNotify) {
      const cmd = sent.at(-1)
      assert.equal(cmd.at(-3), '--', 'notify-send must pass -- before positional args')
      const text = cmd.at(-1)
      assert(text.length <= 1024, `notification body exceeded 1024 chars: ${text.length}`)
      assert(!text.includes('<') && !text.includes('>'), `unescaped markup in notification: ${text}`)
      assert(!/&[a-z]*$/.test(text), `truncated mid-XML-entity: ${text}`)
    }
  }
}, {
  domain: c => Array.isArray(c.steps) && c.steps.length >= 1 &&
    c.steps.every(s => s && Array.isArray(s.labels))
})

// ---------------------------------------------------------------------------
// 19. AudioSlider.qml Wayland touch drag, compositor refocus hover, wheel
//     opt-in, cancelDrag, and RTL mirroring
// ---------------------------------------------------------------------------

checkProperty('prop_audio_slider_drag_touch_and_cancel_state_machine', 21, 256, rng => {
  const min = rng.pick([0, -1])
  const max = min < 0 ? rng.pick([1, 2, 10]) : rng.pick([1, 1.5, 100])
  return {
    min,
    max,
    mirrored: rng.bool(),
    wheelOptIn: rng.bool(),
    isTouch: rng.bool(),
    events: Array.from({ length: rng.int(1, 16) }, () => ({
      kind: rng.pick(['move_touch', 'move_hover_refocus', 'move_mouse', 'wheel', 'disable', 'cancel']),
      x: rng.range(-30, 260),
      deltaY: rng.pick([120, -120, 60, 0])
    }))
  }
}, c => {
  const moved = [], released = []
  const Qt = {
    LeftButton: 1, RightButton: 2,
    MouseEventNotSynthesized: 0, MouseEventSynthesizedByQt: 2
  }
  const track = { x: 10, width: 180 }
  const settleTimer = { running: false, stop() { this.running = false }, restart() { this.running = true } }
  const Util = {
    wheelSteps(acc, dy) {
      const total = acc + dy
      const steps = Math.trunc(total / 120)
      return { steps, remainder: total - steps * 120 }
    }
  }
  const root = {
    minimum: c.min, maximum: c.max, step: 0.05, integer: false,
    value: c.min, liveValue: c.min, dragging: false,
    wheelAdjustsSliders: c.wheelOptIn, wheelAccumulator: 0,
    mirrored: c.mirrored,
    get range() { return Math.max(0.0001, this.maximum - this.minimum) },
    moved: v => moved.push(v),
    released: v => released.push(v),
    rightClicked: () => {}
  }
  const pointer = { pressed: false, touchDrag: false }
  const ctx = vm.createContext({ Qt, track, settleTimer, Util, root, pointer })
  // Load real setLive, cancelDrag, applyX, and pointer handlers directly from AudioSlider.qml.
  const setLiveMatch = sliderSource.match(/  function setLive\(v\) \{[\s\S]*?^  \}/m)
  const cancelMatch = sliderSource.match(/  function cancelDrag\(\) \{[\s\S]*?^  \}/m)
  const applyXMatch = sliderSource.match(/    function applyX\(x\) \{[\s\S]*?^    \}/m)
  const onPressedMatch = sliderSource.match(/    onPressed: m => \{([\s\S]*?)^    \}/m)
  const onPosMatch = sliderSource.match(/    onPositionChanged: m => \{([\s\S]*?)^    \}/m)
  const onRelMatch = sliderSource.match(/    onReleased: m => \{([\s\S]*?)^    \}/m)
  const onCancelMatch = sliderSource.match(/    onCanceled: ([^\n]+)/m)
  const onWheelMatch = sliderSource.match(/    onWheel: w => \{([\s\S]*?)^    \}/m)
  assert(setLiveMatch && cancelMatch && applyXMatch && onPressedMatch && onPosMatch && onRelMatch && onCancelMatch && onWheelMatch)

  root.setLive = vm.runInContext('(function(v) { with (root) {' + setLiveMatch[0].replace(/^  function setLive\(v\) \{|\}$/g, '') + '} })', ctx)
  root.cancelDrag = vm.runInContext('(function() { with (root) {' + cancelMatch[0].replace(/^  function cancelDrag\(\) \{|\}$/g, '') + '} })', ctx)
  const applyX = vm.runInContext('(function(x) {' + applyXMatch[0].replace(/^    function applyX\(x\) \{|\}$/g, '') + '})', ctx)
  ctx.applyX = applyX
  const onPressed = vm.runInContext('(function(m) { with (pointer) {' + onPressedMatch[1] + '} })', ctx)
  const onPositionChanged = vm.runInContext('(function(m) { with (pointer) {' + onPosMatch[1] + '} })', ctx)
  const onReleased = vm.runInContext('(function(m) { with (pointer) {' + onRelMatch[1] + '} })', ctx)
  const onCanceled = vm.runInContext('(function() { with (pointer) {' + onCancelMatch[1] + '} })', ctx)
  const onWheel = vm.runInContext('(function(w) { with (pointer) {' + onWheelMatch[1] + '} })', ctx)

  // Start drag (touch or mouse).
  pointer.pressed = true
  onPressed({
    button: Qt.LeftButton,
    buttons: c.isTouch ? 0 : Qt.LeftButton,
    source: c.isTouch ? Qt.MouseEventSynthesizedByQt : Qt.MouseEventNotSynthesized,
    x: 100
  })
  assert.equal(root.dragging, true)
  assert.equal(pointer.touchDrag, c.isTouch)

  for (const ev of c.events) {
    if (ev.kind === 'move_touch') {
      const wasDragging = root.dragging
      onPositionChanged({
        buttons: 0, // Wayland touch-synthesized move leaves mouse.buttons empty!
        source: Qt.MouseEventSynthesizedByQt,
        x: ev.x
      })
      if (wasDragging && pointer.pressed) {
        assert.equal(root.dragging, true, 'touch move with empty buttons must NOT cancel active drag')
      }
    } else if (ev.kind === 'move_hover_refocus') {
      const wasDragging = root.dragging
      const wasTouch = pointer.touchDrag
      onPositionChanged({
        buttons: 0,
        source: Qt.MouseEventNotSynthesized,
        x: ev.x
      })
      if (wasDragging && wasTouch && pointer.pressed) {
        assert.equal(root.dragging, true, 'compositor hover refocus must NOT cancel active touch drag')
      } else if (wasDragging && !wasTouch) {
        assert.equal(root.dragging, false, 'non-touch unpressed move must cancel stale mouse drag')
      }
    } else if (ev.kind === 'move_mouse') {
      onPositionChanged({
        buttons: Qt.LeftButton,
        source: Qt.MouseEventNotSynthesized,
        x: ev.x
      })
    } else if (ev.kind === 'wheel') {
      const wheel = { angleDelta: { y: ev.deltaY }, accepted: true }
      const before = moved.length
      onWheel(wheel)
      if (!c.wheelOptIn || root.dragging || ev.deltaY === 0) {
        assert.equal(wheel.accepted, false)
        assert.equal(moved.length, before)
      }
    } else if (ev.kind === 'disable') {
      root.cancelDrag()
      assert.equal(root.dragging, false)
      assert.equal(pointer.touchDrag, false)
      assert.equal(root.liveValue, root.value)
    } else if (ev.kind === 'cancel') {
      onCanceled()
      assert.equal(root.dragging, false)
      assert.equal(pointer.touchDrag, false)
    }
  }

  if (root.dragging) {
    pointer.pressed = false
    onReleased({ button: Qt.LeftButton })
    assert.equal(root.dragging, false)
    assert.equal(pointer.touchDrag, false)
  }

  for (const v of moved.concat(released)) {
    assert(v >= c.min && v <= c.max, `slider emitted out-of-range value ${v}`)
  }
}, {
  domain: c => {
    const validKinds = ['move_touch', 'move_hover_refocus', 'move_mouse', 'wheel', 'disable', 'cancel']
    return Number.isFinite(c.min) && Number.isFinite(c.max) && c.max > c.min &&
      c.events.length >= 1 &&
      c.events.every(ev => validKinds.includes(ev.kind) && Number.isFinite(ev.x) && Number.isFinite(ev.deltaY))
  }
})

// ---------------------------------------------------------------------------
// 20. AudioNodeModel.qml preserves delegate identity on add/remove/reorder
// ---------------------------------------------------------------------------

checkProperty('prop_audio_node_model_preserves_delegate_identity', 22, 256, rng => {
  const steps = Array.from({ length: rng.int(2, 10) }, () => {
    const gen = rng.int(0, 6) === 0 ? 'g2' : 'g1'
    const ids = []
    const len = rng.int(0, 8)
    for (let i = 0; i < len; i++) ids.push(rng.int(1, 7))
    return { gen, ids }
  })
  return { steps }
}, c => {
  let rows = []
  let nextToken = 1
  const ctx = {
    Model, nodes: [], gen: 'g1', objects: {},
    get count() { return rows.length },
    get: idx => rows[idx],
    move: (from, to, n) => {
      const moved = rows.splice(from, n)
      rows.splice(to, 0,...moved)
    },
    insert: (idx, item) => rows.splice(idx, 0, {...item, _delegateToken: nextToken++ }),
    remove: (idx, n) => rows.splice(idx, n)
  }
  ctx.root = ctx
  vm.createContext(ctx)
  for (const match of panelSectionSource.matchAll(/^    function (?:nodeForKey|sync)\([^\n]*\) \{(?:[^\n]*\}|[\s\S]*?^    \})/gm)) {
    vm.runInContext(match[0], ctx)
  }

  for (const step of c.steps) {
    const beforeTokens = new Map(rows.map(r => [r.nodeKey, r._delegateToken]))
    ctx.gen = step.gen
    ctx.nodes = step.ids.map(id => makeQmlNode(id, 'Stream/Output/Audio'))
    ctx.sync()

    const expectedKeys = []
    const seen = new Set()
    for (const id of step.ids) {
      const key = `${step.gen}:${id}:${id}`
      if (!seen.has(key)) { seen.add(key); expectedKeys.push(key) }
    }
    assert.deepEqual(rows.map(r => r.nodeKey), expectedKeys)
    // Every surviving key must retain its exact delegate token (no destroy/incubate churn!).
    for (const r of rows) {
      assert.equal(typeof r.nodeKey, 'string', 'ListModel must only store string keys, never raw QObjects')
      if (beforeTokens.has(r.nodeKey)) {
        assert.equal(r._delegateToken, beforeTokens.get(r.nodeKey),
          `delegate for surviving node ${r.nodeKey} was destroyed and recreated`)
      }
      assert(ctx.nodeForKey(r.nodeKey) !== null)
    }
  }
}, {
  shrink: c => {
    const out = shrinkValue(c)
    for (let i = 0; i < Math.min(c.steps.length, 6); i++) {
      if (c.steps[i].gen === 'g2') {
        const steps = c.steps.slice()
        steps[i] = {...steps[i], gen: 'g1' }
        out.push({...c, steps })
      }
    }
    return out
  },
  domain: c => Array.isArray(c.steps) && c.steps.length >= 1 &&
    c.steps.every(step => step && (step.gen === 'g1' || step.gen === 'g2') &&
      Array.isArray(step.ids) && step.ids.every(id => Number.isInteger(id) && id >= 1))
})

// ---------------------------------------------------------------------------
// 21. AdvancedAudio.qml behavioral vm invariants: adjustBalanceAtCursor
//     [-1, 1] clamping & hover-scroll / keyboardScrolling cursor isolation
// ---------------------------------------------------------------------------

checkProperty('prop_advanced_audio_balance_clamping_and_hover_scroll', 23, 256, rng => ({
  leftVol: rng.range(0, 1.5),
  rightVol: rng.range(0, 1.5),
  delta: rng.pick([
    rng.int(-25, 25),
    rng.range(-15, 15),
    -1, 1, -10, 10, 0
  ]),
  targetKind: rng.int(0, 2), // 0=outputBalance, 1=inputBalance, 2=otherRow
  mutationBusy: rng.bool(),
  keyboardScrolling: rng.bool(),
  initialSelected: rng.int(0, 12),
  hoverIndex: rng.int(0, 12),
  contentY: rng.int(0, 600),
  viewportHeight: rng.int(220, 600),
  itemTop: rng.int(0, 1000),
  itemHeight: rng.int(24, 96)
}), c => {
  const changes = []
  const outputDevice = {
    id: 1, name: 'alsa_output.stereo', ready: true, isSink: true,
    audio: { channels: [3, 4], volumes: [c.leftVol, c.rightVol] },
    properties: { 'object.serial': '101' }
  }
  const inputDevice = {
    id: 2, name: 'alsa_input.stereo', ready: true, isSink: false,
    audio: { channels: [3, 4], volumes: [c.leftVol, c.rightVol] },
    properties: { 'object.serial': '102' }
  }
  const flick = { contentY: c.contentY, height: c.viewportHeight, contentHeight: 2000 }
  const rows = Array.from({ length: 13 }, (_, idx) => ({ id: 'row-' + idx }))
  const ctx = {
    Model,
    PwAudioChannel: { FrontLeft: 3, FrontRight: 4 },
    Style: { space: n => n },
    outputDevice,
    inputDevice,
    activeRow: rows[c.initialSelected],
    routingControl: 2,
    cursorActive: false,
    audioMutationBusy: c.mutationBusy,
    keyboardScrolling: c.keyboardScrolling,
    scrollArea: { contentItem: flick },
    mutableAudioNode: node => !!node && node.ready === true && !!node.audio,
    service: {
      changeNode: (node, patch) => { changes.push({ node, patch }); return true }
    }
  }
  ctx.root = ctx
  vm.createContext(ctx)
  for (const fnName of ['balanceFor', 'setBalance', 'focusRow', 'ensureCursorVisible']) {
    const match = advancedSource.match(new RegExp(`^  function ${fnName}\\([^\\n]*\\) \\{(?:[^\\n]*\\}|[\\s\\S]*?^  \\})`, 'm'))
    assert(match, `AdvancedAudio.qml missing function ${fnName}`)
    vm.runInContext(match[0], ctx)
  }
  ctx.outputBal = ctx.balanceFor(outputDevice)
  ctx.inputBal = ctx.balanceFor(inputDevice)
  const navAdjustMatch = advancedSource.match(/^    function adjustRow\(dx\) \{[\s\S]*?^    \}/m)
  assert(navAdjustMatch, 'AdvancedAudio.qml NavSlider missing adjustRow')
  const sliderRowCtx = vm.createContext({
    enabled: !c.mutationBusy,
    balanceMode: true,
    value: c.targetKind === 0 ? ctx.outputBal.value : (c.targetKind === 1 ? ctx.inputBal.value : 0),
    committed: v => {
      if (c.targetKind === 0) ctx.setBalance(outputDevice, v)
      else if (c.targetKind === 1) ctx.setBalance(inputDevice, v)
    }
  })
  vm.runInContext(navAdjustMatch[0], sliderRowCtx)

  // 1. NavSlider.adjustRow + setBalance clamping invariant (, 2cd22f4).
  sliderRowCtx.adjustRow(c.delta)
  const shouldApply = !c.mutationBusy && (c.targetKind === 0 || c.targetKind === 1)
  if (shouldApply) {
    assert.equal(changes.length, 1)
    const emitted = changes[0].patch.balance
    assert(Number.isFinite(emitted) && emitted >= -1 && emitted <= 1,
      `adjustRow escaped [-1, 1]: ${emitted}`)
    const expected = Math.max(-1, Math.min(1, Model.balanceValue(c.leftVol, c.rightVol) + c.delta * 0.1))
    assert(Math.abs(emitted - expected) < 1e-12, `got ${emitted} vs expected ${expected}`)
    assert.equal(changes[0].node, c.targetKind === 0 ? outputDevice : inputDevice)
  } else {
    assert.equal(changes.length, 0)
  }

  // 2. Hover-scroll isolation & keyboardScrolling invariant (, 811ee10).
  ctx.activeRow = rows[c.initialSelected]
  ctx.keyboardScrolling = c.keyboardScrolling
  ctx.focusRow(rows[c.hoverIndex])
  if (c.keyboardScrolling) {
    assert.equal(ctx.activeRow, rows[c.initialSelected], 'pointer hover must not steal cursor during keyboardScrolling')
  } else {
    assert.equal(ctx.activeRow, rows[c.hoverIndex])
    assert.equal(ctx.cursorActive, true)
    assert.equal(ctx.routingControl, 0)
  }

  const item = { height: c.itemHeight, mapToItem: () => ({ x: 0, y: c.itemTop }) }
  flick.contentY = c.contentY
  ctx.keyboardScrolling = false
  ctx.ensureCursorVisible(item)
  assert.equal(flick.contentY, c.contentY, 'mouse hover (keyboardScrolling=false) must never scroll contentY')

  ctx.keyboardScrolling = true
  ctx.ensureCursorVisible(item)
  const topMargin = 100
  const bottomMargin = 12
  const maxY = Math.max(0, flick.contentHeight - c.viewportHeight)
  if (c.itemTop < c.contentY + topMargin) {
    assert.equal(flick.contentY, Math.max(0, Math.min(maxY, c.itemTop - topMargin)))
  } else if (c.itemTop + c.itemHeight > c.contentY + c.viewportHeight - bottomMargin) {
    assert.equal(flick.contentY, Math.max(0, Math.min(maxY, c.itemTop + c.itemHeight + bottomMargin - c.viewportHeight)))
  } else {
    assert.equal(flick.contentY, c.contentY)
  }
}, {
  domain: c => Number.isFinite(c.leftVol) && c.leftVol >= 0 &&
    Number.isFinite(c.rightVol) && c.rightVol >= 0 &&
    Number.isFinite(c.delta) &&
    Number.isInteger(c.targetKind) && c.targetKind >= 0 && c.targetKind <= 2 &&
    Number.isInteger(c.initialSelected) && c.initialSelected >= 0 &&
    Number.isInteger(c.hoverIndex) && c.hoverIndex >= 0 &&
    c.viewportHeight >= 220 && c.itemHeight >= 1 && c.contentY >= 0 && c.itemTop >= 0
})

// ---------------------------------------------------------------------------
// 22. QML static invariants: 100% deterministic sweep across every
//     qml/*/*.qml file + 256 randomized synthetic perturbation property checks
// ---------------------------------------------------------------------------

function collectQmlFiles(dir) {
  const out = []
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) out.push(...collectQmlFiles(full))
    else if (entry.name.endsWith('.qml')) out.push(full)
  }
  return out.sort()
}

function stripQmlComments(src) {
  return src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/[^\n]*/g, '')
}

function extractBalancedBlocks(src, typeName) {
  const blocks = []
  const re = new RegExp(`\\b${typeName}\\s*\\{`, 'g')
  let m
  while ((m = re.exec(src)) !== null) {
    let depth = 1
    let i = m.index + m[0].length
    while (i < src.length && depth > 0) {
      if (src[i] === '{') depth++
      else if (src[i] === '}') depth--
      i++
    }
    blocks.push({ start: m.index, text: src.slice(m.index, i) })
  }
  return blocks
}

const allQmlFiles = collectQmlFiles(path.join(ROOT, 'qml'))
const qmlCache = new Map(allQmlFiles.map(f => [f, stripQmlComments(fs.readFileSync(f, 'utf8'))]))

// Build catalog of local component required properties.
const componentRequiredProps = new Map()
for (const [file, clean] of qmlCache.entries()) {
  const name = path.basename(file, '.qml')
  const reqs = []
  for (const m of clean.matchAll(/^  required property \S+ (\w+)/gm)) {
    reqs.push(m[1])
  }
  if (reqs.length > 0) componentRequiredProps.set(name, reqs)
}

function findCloseProfileMenuViolations(rel, rawSource) {
  const clean = stripQmlComments(rawSource)
  const closeFn = clean.match(/function\s+closeProfileMenus\s*\([^)]*\)\s*\{([\s\S]*?)^  \}/m)
  if (!closeFn) return { found: false, checkedIds: [], violations: [] }
  const body = closeFn[1]
  const declaredIds = new Set(Array.from(clean.matchAll(/\bid\s*:\s*(\w+)/g), m => m[1]))
  const localVars = new Set(Array.from(body.matchAll(/\b(?:var|let|const)\s+(\w+)\b/g), m => m[1]))
  const checkedIds = []

  // Direct dropdown/row close calls:.close(),.closePreferenceMenu(),.closeMemberMenu(), etc.
  for (const m of body.matchAll(/\b(\w+)\.(?:close|close\w*Menu)\s*\(/g)) {
    if (!localVars.has(m[1])) checkedIds.push(m[1])
  }
  // Repeater ids listed in var repeaters = [...]
  for (const m of body.matchAll(/\brepeaters\s*=\s*\[([\s\S]*?)\]/g)) {
    for (const idMatch of m[1].matchAll(/\b([A-Za-z_]\w*)\b/g)) {
      if (!localVars.has(idMatch[1])) checkedIds.push(idMatch[1])
    }
  }

  const violations = []
  for (const refId of checkedIds) {
    if (!declaredIds.has(refId)) {
      violations.push(`${rel}: stale_close_menu_id:${refId}`)
    }
  }
  return { found: true, checkedIds, violations }
}

function findQmlStaticViolations(rel, rawSource, requiredPropsMap) {
  const clean = stripQmlComments(rawSource)
  const violations = []

  // Every Text {... } item must explicitly set textFormat: Text.PlainText.
  for (const blk of extractBalancedBlocks(clean, 'Text')) {
    if (!/\btextFormat\s*:\s*Text\.PlainText\b/.test(blk.text)) {
      violations.push(`${rel}: missing_plain_text`)
    }
  }

  // No unqualified Color.<prop> references (must be Commons.Color.*).
  if (/(?<![.\w])Color\.(?:foreground|background|accent|urgent|popups|border)\b/.test(clean)) {
    violations.push(`${rel}: unqualified_color`)
  }

  // Unique top-level properties and no shadowing of Item.state.
  const topProps = new Set()
  for (const m of clean.matchAll(/^  (?:readonly\s+|required\s+)?property\s+\S+\s+(\w+)/gm)) {
    if (topProps.has(m[1])) violations.push(`${rel}: duplicate_prop:${m[1]}`)
    topProps.add(m[1])
    if (m[1] === 'state') violations.push(`${rel}: shadows_state`)
  }
  const rootMembers = new Set(topProps)
  for (const m of clean.matchAll(/^  (?:signal|function)\s+(\w+)/gm)) rootMembers.add(m[1])

  // Non-member child QML ids must never be dereferenced as root.<id>.
  const childIds = Array.from(clean.matchAll(/\bid\s*:\s*(\w+)/g), m => m[1])
   .filter(id => id !== 'root' && !rootMembers.has(id))
  for (const id of childIds) {
    if (new RegExp(`\\broot\\.${id}\\b`).test(clean)) {
      violations.push(`${rel}: root_child_id:${id}`)
    }
  }

  // Every instantiation of a local component supplies all its required properties.
  for (const [compName, reqs] of requiredPropsMap.entries()) {
    for (const blk of extractBalancedBlocks(clean, compName)) {
      for (const prop of reqs) {
        if (!new RegExp(`\\b${prop}\\s*:`).test(blk.text)) {
          violations.push(`${rel}: missing_required:${compName}.${prop}`)
        }
      }
    }
  }

  // No broken Nerd Font codepoints from 0afeda9 (U+F1E3 soccer ball / U+F2E7 hexagon).
  if (clean.includes('\uf1e3') || clean.includes('\uf2e7')) {
    violations.push(`${rel}: broken_glyph`)
  }

  // Every direct close target and repeater in closeProfileMenus() must be a declared QML id.
  violations.push(...findCloseProfileMenuViolations(rel, clean).violations)

  return violations
}

// 100% deterministic sweep across EVERY real QML file in qml/**/*.qml.
for (const file of allQmlFiles) {
  const rel = path.relative(ROOT, file)
  const raw = fs.readFileSync(file, 'utf8')
  const violations = findQmlStaticViolations(rel, raw, componentRequiredProps)
  assert.deepEqual(violations, [], `${rel} violated QML static invariants: ${violations.join(', ')}`)
}

// Targeted deterministic structural assertions for component-specific historical bugs.
{
  // Row MouseArea declared BEFORE body/action buttons in AudioRow (inherited by AudioActionRow & AudioDevicePrefRow).
  const audioRowClean = qmlCache.get(path.join(ROOT, 'qml/components/AudioRow.qml'))
  const clickAreaIdx = audioRowClean.indexOf('MouseArea {')
  const bodyIdx = audioRowClean.indexOf('id: body')
  assert(clickAreaIdx > 0 && clickAreaIdx < bodyIdx,
    'AudioRow.qml: clickable row MouseArea must precede body content/buttons in z-order')
  for (const rel of ['qml/components/AudioActionRow.qml', 'qml/devices/AudioDevicePrefRow.qml']) {
    const clean = qmlCache.get(path.join(ROOT, rel))
    assert(/\bAudioRow\s*\{/.test(clean), `${rel} must inherit AudioRow for z-ordered click handling`)
  }

  // Panel.qml populates display models via debounced refresh timer in onOpenedChanged.
  const panelClean = qmlCache.get(path.join(ROOT, 'qml/panels/Panel.qml'))
  const onOpenedMatch = panelClean.match(/onOpenedChanged:\s*\{([\s\S]*?)^  \}/m)
  assert(onOpenedMatch && /audioModelRefreshTimer\.restart\(\)/.test(onOpenedMatch[1]),
    'Panel.qml onOpenedChanged must populate models via debounced audioModelRefreshTimer.restart()')

  // Unplug-safe Repeater models (no raw PipeWire QObject arrays).
  for (const live of ['displayAudioSinks', 'displayAudioSources', 'displayAudioStreams', 'displayRecordingStreams']) {
    assert(!new RegExp(`model:\\s*root\\.${live}\\b`).test(panelClean),
      `Panel.qml: raw PipeWire node array used directly as Repeater model: ${live}`)
  }
  const panelSecClean = qmlCache.get(path.join(ROOT, 'qml/components/AudioPanelSection.qml'))
  assert(/ListModel\s*\{[\s\S]*?id:\s*rows\b/.test(panelSecClean),
    'AudioPanelSection.qml must back Repeaters with string-keyed ListModel rows')
  const groupRowClean = qmlCache.get(path.join(ROOT, 'qml/routing/AudioOutputGroupRow.qml'))
  assert(/model:\s*root\.memberLevels\.length\b/.test(groupRowClean),
    'AudioOutputGroupRow.qml must use numeric memberLevels.length Repeater model')

  // Panel preserves fade on close (`onVisibleChanged`) & hands off cleanly.
  assert(/onVisibleChanged:\s*if\s*\(!visible\)\s*root\.clearDisplayAudioModels\(\)/.test(panelClean),
    'Panel.qml must clear display models in onVisibleChanged to preserve fade')
  assert(/quickPanelOpened/.test(panelClean), 'Panel.qml must coordinate quickPanelOpened handoff')

  // AudioPanelSection checks row.ready (mutableAudioNode) before mutating stream audio.
  assert(/readonly property bool ready:\s*root\.p\.mutableAudioNode\(node\)/.test(panelSecClean) &&
    /if\s*\(row\.ready\)\s*root\.p\.toggleAudioNodeMute\(row\.node\)/.test(panelSecClean) &&
    /row\.ready\)\s*root\.p\.setAudioNodeVolume\(/.test(panelSecClean),
    'AudioPanelSection.qml must guard stream mutations with row.ready')

  // AdvancedAudio.qml closes menus via broadcast signal (no stale ids),
  // rename focus restored to keyCatcher, and AudioDevicePrefRow hides labels (including deviceName) while editing.
  const advClean = qmlCache.get(path.join(ROOT, 'qml/panels/AdvancedAudio.qml'))
  assert(/keyCatcher\.forceActiveFocus\(\)/.test(advClean),
    'AdvancedAudio.qml must restore keyboard focus to keyCatcher after rename ends')
  assert(/signal closeAllMenus\(\)/.test(advClean) && /\bcloseAllMenus\(\)/.test(advClean) &&
    /function onCloseAllMenus\(\)\s*\{\s*root\.closeRowMenu\(\)\s*\}/.test(audioRowClean),
    'AdvancedAudio.qml and AudioRow.qml must close row menus via closeAllMenus() signal without stale ids')
  const closeCheck = findCloseProfileMenuViolations('qml/panels/AdvancedAudio.qml', advClean)
  assert.deepEqual(closeCheck.violations, [],
    `closeProfileMenus referenced undeclared ids: ${closeCheck.violations.join(', ')}`)
  const prefRowClean = qmlCache.get(path.join(ROOT, 'qml/devices/AudioDevicePrefRow.qml'))
  assert(/id:\s*labels[\s\S]*?visible:\s*!root\.editingAlias[\s\S]*?subtitle:\s*root\.deviceName/.test(prefRowClean) &&
    /id:\s*aliasField[\s\S]*?implicitHeight:\s*labels\.implicitHeight/.test(prefRowClean),
    'AudioDevicePrefRow.qml must hide labels (including deviceName) while renaming to keep row height stable')

  // AudioDropdown guards null/undefined empty-option commits.
  const dropClean = qmlCache.get(path.join(ROOT, 'qml/components/AudioDropdown.qml'))
  assert(/if\s*\(\s*option\s*===\s*null\s*\|\|\s*option\s*===\s*undefined\s*\)\s*return/.test(dropClean),
    'AudioDropdown.qml must guard null/undefined option commits')
}

// 256 randomized synthetic QML perturbation cases validating every static invariant detector
// (positive detection of injected bugs AND zero false positives on valid synthetic QML).
const localCompNames = Array.from(componentRequiredProps.keys())
checkProperty('prop_qml_static_historical_invariants', 24, 256, rng => ({
  defectKind: rng.int(0, 9), // 0=clean, 1=plainText, 2=Color.*, 3=dupProp, 4=state, 5=root.id, 6=missingReq, 7=glyph, 8=staleDirectCloseId, 9=staleRepeaterId
  propName: 'prop_' + rng.alpha(3, 8),
  childId: 'child_' + rng.alpha(3, 8),
  repId: 'rep_' + rng.alpha(3, 8),
  staleId: 'stale_' + rng.alpha(3, 8),
  closeMethod: rng.pick(['close', 'closePreferenceMenu', 'closeMemberMenu']),
  colorField: rng.pick(['foreground', 'background', 'accent', 'urgent', 'popups', 'border']),
  compIdx: rng.int(0, localCompNames.length - 1),
  brokenGlyph: rng.pick(['\uf1e3', '\uf2e7']),
  commentDecoy: rng.bool()
}), c => {
  const compName = localCompNames[c.compIdx % localCompNames.length]
  const reqs = componentRequiredProps.get(compName)
  const decoyComment = c.commentDecoy
    ? `// Color.${c.colorField} root.${c.childId} \uf1e3 /* property string state */\n`
    : ''
  const reqBindings = reqs
   .filter((_, idx) => !(c.defectKind === 6 && idx === 0))
   .map(p => `    ${p}: 1`)
   .join('\n')
  const directCloseTarget = c.defectKind === 8 ? c.staleId : c.childId
  const repeatersExpr = c.defectKind === 9 ? `[${c.repId}, ${c.staleId}]` : `[${c.repId}]`

  const lines = [
    decoyComment + 'Item {',
    '  id: root',
    `  property string ${c.propName}: "ok"`,
   ...(c.defectKind === 3 ? [`  property string ${c.propName}: "dup"`] : []),
   ...(c.defectKind === 4 ? ['  property string state: "bad"'] : []),
    `  property color fg: ${c.defectKind === 2 ? `Color.${c.colorField}` : `Commons.Color.${c.colorField}`}`,
    '  function closeProfileMenus() {',
    `    if (${directCloseTarget}) ${directCloseTarget}.${c.closeMethod}()`,
    `    var repeaters = ${repeatersExpr}`,
    '    for (var r = 0; r < repeaters.length; r++) {',
    '      var row = repeaters[r].itemAt(0)',
    '      if (row) row.closeProfileMenu()',
    '    }',
    '  }',
    '  Text {',
    `    id: ${c.childId}`,
   ...(c.defectKind === 1 ? [] : ['    textFormat: Text.PlainText']),
    `    text: "${c.defectKind === 7 ? c.brokenGlyph : 'safe'}"`,
   ...(c.defectKind === 5 ? [`    opacity: root.${c.childId}.visible ? 1 : 0`] : []),
    '  }',
    '  Repeater {',
    `    id: ${c.repId}`,
    '  }',
    `  ${compName} {`,
    reqBindings,
    '  }',
    '}'
  ]
  const synthetic = lines.join('\n')
  const violations = findQmlStaticViolations('synthetic.qml', synthetic, componentRequiredProps)

  if (c.defectKind === 0) {
    assert.deepEqual(violations, [], `valid synthetic QML triggered false positive: ${violations}`)
  } else {
    const expectedTag = [
      '', 'missing_plain_text', 'unqualified_color', `duplicate_prop:${c.propName}`,
      'shadows_state', `root_child_id:${c.childId}`, `missing_required:${compName}.${reqs[0]}`,
      'broken_glyph', `stale_close_menu_id:${c.staleId}`, `stale_close_menu_id:${c.staleId}`
    ][c.defectKind]
    assert(violations.some(v => v.includes(expectedTag)),
      `detector missed injected ${expectedTag}; got ${JSON.stringify(violations)}`)
  }
}, {
  domain: c => Number.isInteger(c.defectKind) && c.defectKind >= 0 && c.defectKind <= 9 &&
    /^prop_[A-Za-z]+$/.test(c.propName) &&
    /^child_[A-Za-z]+$/.test(c.childId) &&
    /^rep_[A-Za-z]+$/.test(c.repId) &&
    /^stale_[A-Za-z]+$/.test(c.staleId) &&
    ['close', 'closePreferenceMenu', 'closeMemberMenu'].includes(c.closeMethod) &&
    ['foreground', 'background', 'accent', 'urgent', 'popups', 'border'].includes(c.colorField) &&
    Number.isInteger(c.compIdx) && c.compIdx >= 0 && c.compIdx < localCompNames.length &&
    (c.brokenGlyph === '\uf1e3' || c.brokenGlyph === '\uf2e7')
})

// ---------------------------------------------------------------------------
// 23. AudioDropdown.qml disabled/hidden open guard, commit/empty-option guard
//     & selection logic
// ---------------------------------------------------------------------------

function loadAudioDropdownHelpers() {
  const source = fs.readFileSync(path.join(ROOT, 'qml/components/AudioDropdown.qml'), 'utf8')
  return function makeDropdown(initial) {
    const events = { changed: [], selectionChanged: [], dismissed: 0, opened: 0, closed: 0 }
    const ctx = {
      multiple: !!initial.multiple,
      value: initial.value ?? '',
      values: Array.isArray(initial.values) ? initial.values.slice() : [],
      options: Array.isArray(initial.options) ? initial.options.slice() : [],
      menu: {
        visible: !!initial.initiallyOpen,
        dismiss() { this.visible = false; events.dismissed++ },
        open() { this.visible = true; events.opened++ },
        close() { this.visible = false; events.closed++ }
      },
      get popupOpen() { return this.menu.visible },
      enabled: initial.enabled !== undefined ? !!initial.enabled : true,
      visible: initial.visible !== undefined ? !!initial.visible : true,
      changed(v) { events.changed.push(v); ctx.value = v },
      selectionChanged(vs) { events.selectionChanged.push(vs.slice()); ctx.values = vs.slice() }
    }
    ctx.root = ctx
    vm.createContext(ctx)
    loadQmlFunctions(source, ctx)
    return { ctx, events }
  }
}

const makeDropdown = loadAudioDropdownHelpers()

checkProperty('prop_audio_dropdown_commit_and_empty_guard', 25, 256, rng => {
  const count = rng.int(0, 8)
  const options = []
  for (let i = 0; i < count; i++) {
    const val = `opt-${i}-${rng.ident(2, 5)}`
    options.push(rng.bool() ? { value: val, label: `Label ${i}` } : val)
  }
  return {
    multiple: rng.bool(),
    enabled: rng.bool(),
    visible: rng.bool(),
    initiallyOpen: rng.bool(),
    options,
    commitKind: rng.int(0, 3), // 0: null, 1: undefined, 2: valid option, 3: toggle twice
    pickIdx: count > 0 ? rng.int(0, count - 1) : 0
  }
}, input => {
  // Commit 6c324f1: open()/toggle() must never open a disabled or hidden dropdown,
  // while toggle() must still close an already-open menu.
  const { ctx: toggleCtx } = makeDropdown({
    enabled: input.enabled,
    visible: input.visible,
    initiallyOpen: input.initiallyOpen,
    options: input.options
  })
  toggleCtx.toggle()
  if (input.initiallyOpen) {
    assert.equal(toggleCtx.popupOpen, false, 'toggle must close an open menu')
  } else {
    assert.equal(toggleCtx.popupOpen, input.enabled && input.visible,
      'disabled or hidden dropdown must never open on toggle')
  }
  toggleCtx.close()
  toggleCtx.open()
  assert.equal(toggleCtx.popupOpen, input.enabled && input.visible,
    'disabled or hidden dropdown must never open')

  const { ctx, events } = makeDropdown({
    multiple: input.multiple,
    options: input.options,
    value: '',
    values: []
  })
  if (input.commitKind === 0 || input.commitKind === 1 || input.options.length === 0) {
    ctx.commit(input.commitKind === 0 ? null : undefined)
    assert.equal(events.changed.length, 0, 'null/undefined commit emitted changed')
    assert.equal(events.selectionChanged.length, 0, 'null/undefined commit emitted selectionChanged')
    assert.equal(events.dismissed, 0, 'null/undefined commit dismissed menu')
    return
  }
  const opt = input.options[input.pickIdx % input.options.length]
  const key = ctx.optVal(opt)
  ctx.commit(opt)
  assert.equal(ctx.isSelected(opt), true, 'committed option must be selected')
  if (!input.multiple) {
    assert.deepEqual(events.changed, [key])
    assert.equal(events.dismissed, 1)
    assert.equal(ctx.currentLabel(), ctx.optLabel(opt))
  } else {
    assert.deepEqual(events.selectionChanged[0], [key])
    if (input.commitKind === 3) {
      ctx.commit(opt)
      assert.equal(ctx.isSelected(opt), false, 'second multi-select commit must deselect')
      assert.equal(ctx.currentLabel(), '')
    }
  }
}, {
  domain: c => {
    if (!Number.isInteger(c.commitKind) || c.commitKind < 0 || c.commitKind > 3) return false
    if (!Number.isInteger(c.pickIdx) || c.pickIdx < 0) return false
    if (!Array.isArray(c.options)) return false
    const seen = new Set()
    for (const opt of c.options) {
      if (typeof opt === 'string') {
        if (opt.length === 0 || seen.has(opt)) return false
        seen.add(opt)
      } else if (opt && typeof opt === 'object') {
        if (typeof opt.value !== 'string' || opt.value.length === 0 || seen.has(opt.value)) return false
        if (typeof opt.label !== 'string' || opt.label.length === 0) return false
        seen.add(opt.value)
      } else {
        return false
      }
    }
    return true
  }
})

// ---------------------------------------------------------------------------
// 24. Cross-module invariant regression properties
// ---------------------------------------------------------------------------

checkProperty('prop_output_group_cap_and_legacy_ownership', 26, 128, rng => ({
  id: rng.hex(16),
  memberCount: rng.int(1, 14),
  legacyVirtual: rng.pick(['true', '1', 'false', '']),
  legacyDesc: rng.pick(['Omarchy_Output_Group', 'Other Sink', '']),
  foreignAppId: rng.pick(['', 'untrusted.application'])
}), c => {
  const sink = 'omarchy_audio_group_' + c.id
  const members = Array.from({ length: c.memberCount }, (_, i) => `alsa_output.m${i}`)
  const parsed = Model.parseAudioRules(JSON.stringify({
    version: 1,
    outputGroups: [{ id: c.id, name: 'Group', sink, members }]
  }))
  const expectGroup = c.memberCount >= 2 && c.memberCount <= 8
  assert.equal(parsed.outputGroups.length, expectGroup ? 1 : 0)
  if (expectGroup) assert.equal(parsed.outputGroups[0].members.length, c.memberCount)

  const legacySink = {
    name: sink, isSink: true, isStream: false, ready: true, audio: { volume: 1, muted: false },
    properties: {
      'media.class': 'Audio/Sink',
      'node.virtual': c.legacyVirtual,
      'node.description': c.legacyDesc,
     ...(c.foreignAppId ? { 'application.id': c.foreignAppId } : {})
    }
  }
  const expectOwned = (c.legacyVirtual === 'true' || c.legacyVirtual === '1') &&
    c.legacyDesc === 'Omarchy_Output_Group' && c.foreignAppId === ''
  assert.equal(Model.isManagedOutputGroupSink(legacySink), expectOwned)
  assert.equal(Model.classifyAudioNodes([legacySink]).sinks.length, expectOwned ? 1 : 0)
}, {
  domain: c => /^[0-9a-f]{16}$/.test(c.id) && Number.isInteger(c.memberCount) && c.memberCount >= 1 &&
    ['true', '1', 'false', ''].includes(c.legacyVirtual) &&
    ['Omarchy_Output_Group', 'Other Sink', ''].includes(c.legacyDesc) &&
    ['', 'untrusted.application'].includes(c.foreignAppId)
})

checkProperty('prop_storage_eviction_unicode_mac_and_route_options', 27, 64, rng => ({
  extraProfiles: rng.int(1, 20),
  extraRules: rng.int(1, 20),
  sep: rng.pick(['\u00a0', '\u200b', '\u200c', '\u200d', '\ufeff']),
  dupIndex: rng.int(512, 560)
}), c => {
  // last-N eviction, last-wins on re-spelled MAC, strict MAC validation.
  const bt = { 'AA:BB:CC:DD:EE:FF': 'old', 'hw:00:11:22:33:44:55': 'bad-prefix' }
  const totalBt = 128 + c.extraProfiles
  for (let i = 1; i < totalBt; i++) {
    const hex = i.toString(16).padStart(4, '0')
    bt[`00:11:22:33:${hex.slice(0, 2)}:${hex.slice(2)}`] = `p-${i}`
  }
  bt['aa-bb-cc-dd-ee-ff'] = 'newest'
  const prefs = Model.parseAudioPreferences(JSON.stringify({ version: 1, bluetoothProfiles: bt }))
  assert.equal(Object.keys(prefs.bluetoothProfiles).length, 128)
  assert.equal(prefs.bluetoothProfiles['aabbccddeeff'], 'newest')
  assert.equal(prefs.bluetoothProfiles['001122334455'], undefined)
  assert.equal(Model.normalizedBluetoothAddress('hw:00:11:22:33:44:55'), '')

  // appRules keep last 64 with newest duplicate winning.
  const rawRules = [{ app: 'Firefox', direction: 'playback', target: 'old' }]
  for (let i = 1; i < 64 + c.extraRules; i++) {
    rawRules.push({ app: `app-${i}`, direction: 'playback', target: 'speakers' })
  }
  rawRules.push({ app: 'firefox', direction: 'playback', target: 'headphones' })
  const parsedRules = Model.parseAudioRules(JSON.stringify({ version: 1, appRules: rawRules }))
  assert.equal(parsedRules.appRules.length, 64)
  assert.deepEqual(parsedRules.appRules.at(-1), { app: 'firefox', direction: 'playback', target: 'headphones' })

  // NBSP/ZWS/BOM normalization and Unicode scalar identifier length.
  assert.equal(Model.normalizeAppKey(`Firefox${c.sep}ESR`), 'firefox esr')
  const scalar160 = 'a'.repeat(159) + '🎧'
  assert.equal(Model.sanitizeIdentifier(scalar160, 160), scalar160)
  assert.equal(Model.sanitizeIdentifier(scalar160 + 'x', 160), '')

  // duplicate serial spanning index 512 is never emitted; >4096 fails closed.
  const devs = Array.from({ length: c.dupIndex + 1 }, (_, i) => ({
    name: `dev-${i}`, nickname: `Dev ${i}`, ready: true,
    properties: { 'object.serial': i === 0 || i === c.dupIndex ? '10' : String(1000 + i) }
  }))
  const optsNoDef = Model.streamOutputOptions(devs, null).map(o => o.value)
  const optsWithDef = Model.streamOutputOptions(devs, devs[0]).map(o => o.value)
  assert(!optsNoDef.includes('override:10'), 'emitted duplicate serial spanning index 512')
  assert(!optsWithDef.includes('default:10') && !optsWithDef.includes('override:10'),
    'emitted default/override for duplicate serial spanning index 512')
  const huge = Array.from({ length: 4097 }, (_, i) => ({
    name: `h-${i}`, ready: true, properties: { 'object.serial': String(i + 1) }
  }))
  assert.deepEqual(Model.streamOutputOptions(huge, huge[0]), [])
}, {
  domain: c => Number.isInteger(c.extraProfiles) && c.extraProfiles >= 1 &&
    Number.isInteger(c.extraRules) && c.extraRules >= 1 &&
    ['\u00a0', '\u200b', '\u200c', '\u200d', '\ufeff'].includes(c.sep) &&
    Number.isInteger(c.dupIndex) && c.dupIndex >= 512
})

checkProperty('prop_platform_audio_hints_and_virtual_input_controls', 28, 128, rng => {
  const hiddenCount = rng.int(0, 75)
  const replacedCount = rng.int(0, 75)
  const nodeName = 'dev_' + rng.alpha(3, 8)
  const peerPresent = rng.bool()
  const selfRuleOnly = rng.bool()
  const vLeft = Math.round(rng.range(0, 1) * 100) / 100
  const vRight = Math.round(rng.range(0, 1) * 100) / 100
  const muted = rng.bool()
  const serialMatch = rng.bool()
  const stereo = rng.bool()
  return { hiddenCount, replacedCount, nodeName, peerPresent, selfRuleOnly, vLeft, vRight, muted, serialMatch, stereo }
}, c => {
  const hints = Model.parsePlatformAudio(JSON.stringify({
    hidden: Array.from({ length: c.hiddenCount }, (_, i) => i % 7 === 0 ? '[bad' : `hid_${i}`),
    replaced: Array.from({ length: c.replacedCount }, (_, i) => ({ node: `rep_${i}`, by: `by_${i}` }))
  }))
  assert(hints.hidden.length <= 64)
  assert(hints.replaced.length <= 64)

  const repHints = Model.parsePlatformAudio(JSON.stringify({
    replaced: [{ node: c.nodeName, by: c.selfRuleOnly ? c.nodeName : 'replacement_mic' }]
  }))
  const graphNames = c.peerPresent ? [c.nodeName, 'replacement_mic'] : [c.nodeName]
  assert.equal(Model.platformHidesNode(c.nodeName, repHints, graphNames), !c.selfRuleOnly && c.peerPresent)

  const vNode = {
    id: 77, name: 'virtual_' + c.nodeName, ready: true, isSink: false, isStream: false, audio: null, type: 0,
    properties: { 'object.serial': '770', 'media.class': 'Audio/Source/Virtual' }
  }
  const vols = c.stereo ? [c.vLeft, c.vRight] : [c.vLeft]
  const peak = c.stereo ? Math.max(c.vLeft, c.vRight) : c.vLeft
  const outputs = {
    virtualInputs: {
      '77': {
        id: 77, serial: c.serialMatch ? '770' : '771', name: vNode.name,
        volume: peak, muted: c.muted, volumes: vols, channels: c.stereo ? [3, 4] : [2],
        channelCount: vols.length, known: true
      }
    }
  }
  assert.equal(Model.usableInputNode(vNode, null, outputs), c.serialMatch)
  assert.equal(Model.isMutableAudioNode([vNode], vNode, outputs), c.serialMatch)
  assert.equal(Model.readNodeVolume(vNode, outputs), c.serialMatch ? peak : 0)
  assert.equal(Model.readNodeMuted(vNode, !c.muted, outputs), c.serialMatch ? c.muted : !c.muted)
  assert.equal(Model.inputPeakSupported(vNode), false)
  const bal = Model.nodeStereoBalance(vNode, 3, 4, outputs)
  assert.equal(bal.available, c.serialMatch && c.stereo)
}, {
  domain: c => Number.isInteger(c.hiddenCount) && c.hiddenCount >= 0 &&
    Number.isInteger(c.replacedCount) && c.replacedCount >= 0 &&
    /^dev_[A-Za-z]+$/.test(c.nodeName) &&
    Number.isFinite(c.vLeft) && c.vLeft >= 0 && c.vLeft <= 1 &&
    Number.isFinite(c.vRight) && c.vRight >= 0 && c.vRight <= 1
})

console.log(`PASS: ${passedProperties} JS/QML bug-history properties (${totalCases} generated cases, base seed=${BASE_SEED})`)
