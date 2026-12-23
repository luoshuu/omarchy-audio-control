#!/usr/bin/env node
'use strict'

const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const Model = require('../qml/core/Model.js')

// ---------------------------------------------------------------------------
// 1. Platform audio hints parsing & ReDoS/size/entry bounds
// ---------------------------------------------------------------------------

assert.deepEqual(Model.parsePlatformAudio(''), { hidden: [], replaced: [] })
assert.deepEqual(Model.parsePlatformAudio(null), { hidden: [], replaced: [] })
assert.deepEqual(Model.parsePlatformAudio(undefined), { hidden: [], replaced: [] })
assert.deepEqual(Model.parsePlatformAudio('not json'), { hidden: [], replaced: [] })
assert.deepEqual(Model.parsePlatformAudio('[]'), { hidden: [], replaced: [] })
assert.deepEqual(Model.parsePlatformAudio('null'), { hidden: [], replaced: [] })
assert.deepEqual(Model.parsePlatformAudio('42'), { hidden: [], replaced: [] })

// Oversized file (> 64 KiB) in both ASCII and multi-byte UTF-8 returns empty hints.
const overAscii = JSON.stringify({ hidden: ['valid_node'], pad: 'a'.repeat(65536) })
assert(Buffer.byteLength(overAscii, 'utf8') > 65536)
assert.deepEqual(Model.parsePlatformAudio(overAscii), { hidden: [], replaced: [] })

const overUtf8 = JSON.stringify({ hidden: ['valid_node'], pad: 'é'.repeat(33000) })
assert(overUtf8.length < 65536 && Buffer.byteLength(overUtf8, 'utf8') > 65536)
assert.deepEqual(Model.parsePlatformAudio(overUtf8), { hidden: [], replaced: [] })

// Pattern length cap (<= 256 chars) and entry count cap (<= 64).
const exact256 = 'a'.repeat(256)
const tooLong257 = 'b'.repeat(257)
const boundedHints = Model.parsePlatformAudio(JSON.stringify({
  hidden: [exact256, tooLong257, '', 123, '[invalid-regex', 'dsp_internal_.*'],
  replaced: [
    null,
    [],
    { node: '[bad', by: 'good' },
    { node: 'good', by: '[bad' },
    { node: tooLong257, by: 'ok' },
    { node: 'alsa_input\\.hw', by: 'platform_mic_virtual' }
  ]
}))
assert.equal(boundedHints.hidden.length, 2)
assert.equal(Model.platformHidesNode(exact256, boundedHints, []), true)
assert.equal(Model.platformHidesNode(tooLong257, boundedHints, []), false)
assert.equal(Model.platformHidesNode('dsp_internal_eq', boundedHints, []), true)
assert.equal(boundedHints.replaced.length, 1)

const capped = Model.parsePlatformAudio(JSON.stringify({
  hidden: Array.from({ length: 100 }, (_, i) => `h_${i}`),
  replaced: Array.from({ length: 100 }, (_, i) => ({ node: `n_${i}`, by: `b_${i}` }))
}))
assert.equal(capped.hidden.length, 64)
assert.equal(capped.replaced.length, 64)
assert.equal(Model.platformHidesNode('h_63', capped, []), true)
assert.equal(Model.platformHidesNode('h_64', capped, []), false)

// Whole-name anchoring, replaced-present, replaced-absent, and self-replacement ignored.
const hints = Model.parsePlatformAudio(JSON.stringify({
  hidden: ['dsp_stage', 'internal_.*'],
  replaced: [
    { node: 'alsa_input\\.raw', by: 'platform_virtual_mic' },
    { node: 'shared_.*', by: 'shared_.*' }
  ]
}))
assert.equal(Model.platformHidesNode('dsp_stage', hints, []), true)
assert.equal(Model.platformHidesNode('dsp_stage_2', hints, []), false, 'patterns must match the whole node name')
assert.equal(Model.platformHidesNode('prefix_dsp_stage', hints, []), false)
assert.equal(Model.platformHidesNode('internal_filter', hints, []), true)
assert.equal(Model.platformHidesNode('alsa_input.raw', hints, ['alsa_input.raw']), false,
  'replaced node must stay visible when replacement is absent')
assert.equal(Model.platformHidesNode('alsa_input.raw', hints, ['alsa_input.raw', 'platform_virtual_mic']), true,
  'replaced node must be hidden when replacement exists')
assert.equal(Model.platformHidesNode('shared_one', hints, ['shared_one']), false,
  'a node must never replace itself')
assert.equal(Model.platformHidesNode('shared_one', hints, ['shared_one', 'shared_two']), true,
  'another distinct node matching by hides the replaced node')
assert.equal(Model.platformHidesNode('', hints, ['platform_virtual_mic']), false)
assert.equal(Model.platformHidesNode('dsp_stage', null, []), false)

// ---------------------------------------------------------------------------
// 2. classifyAudioNodes with platformHints + untyped Audio/Source/Virtual
// ---------------------------------------------------------------------------

const sinkVisible = { id: 1, name: 'alsa_output.speakers', isSink: true, isStream: false, ready: true, audio: {}, properties: { 'object.serial': '101' } }
const sinkHidden = { id: 2, name: 'internal_sink', isSink: true, isStream: false, ready: true, audio: {}, properties: { 'object.serial': '102' } }
const micRaw = { id: 3, name: 'alsa_input.raw', isSink: false, isStream: false, ready: true, audio: { volume: 0.7, muted: false }, properties: { 'object.serial': '103' } }
const micVirtualPreReady = { id: 4, name: 'platform_virtual_mic', isSink: false, isStream: false, ready: false, audio: null, type: 0 }
const micVirtualReady = {
  id: 4, name: 'platform_virtual_mic', isSink: false, isStream: false, ready: true, audio: null, type: 0,
  properties: { 'object.serial': '104', 'media.class': 'Audio/Source/Virtual', 'node.description': 'Platform Microphone' }
}
const playbackVisible = { id: 5, name: 'firefox', isSink: true, isStream: true, ready: true, audio: {}, properties: { 'object.serial': '105', 'application.name': 'Firefox' } }
const playbackHidden = { id: 6, name: 'internal_dsp_playback', isSink: true, isStream: true, ready: true, audio: {}, properties: { 'object.serial': '106', 'application.name': 'DSP' } }
const recordingVisible = { id: 7, name: 'obs_rec', isSink: false, isStream: true, ready: true, audio: {}, properties: { 'object.serial': '107', 'application.name': 'OBS' } }
const recordingHidden = { id: 8, name: 'internal_dsp_capture', isSink: false, isStream: true, ready: true, audio: {}, properties: { 'object.serial': '108', 'application.name': 'DSP Mic' } }
const peakMonitor = { id: 9, name: 'quickshell-peak-monitor', isSink: false, isStream: true, ready: true, audio: {}, properties: { 'object.serial': '109' } }

const virtualOutputs = {
  availability: {},
  volume: null,
  virtualInputs: {
    '4': {
      id: 4, serial: '104', name: 'platform_virtual_mic', generation: 'g1',
      volume: 0.8, muted: false, volumes: [0.4, 0.8], channels: [3, 4], channelCount: 2, known: true
    }
  }
}

// Backward compatibility: omitting platformHints and outputs keeps existing behavior.
const withoutHints = Model.classifyAudioNodes([sinkVisible, sinkHidden, micRaw, playbackVisible, playbackHidden, recordingVisible, recordingHidden, peakMonitor])
assert.deepEqual(withoutHints.sinks.map(n => n.name), ['alsa_output.speakers', 'internal_sink'])
assert.deepEqual(withoutHints.sources.map(n => n.name), ['alsa_input.raw'])
assert.deepEqual(withoutHints.playbackStreams.map(n => n.name), ['firefox', 'internal_dsp_playback'])
assert.deepEqual(withoutHints.recordingStreams.map(n => n.name), ['obs_rec', 'internal_dsp_capture'])

// With platformHints and pre-ready virtual source: raw mic is replaced and virtual source enters sources so PwObjectTracker binds it.
const withHintsPreReady = Model.classifyAudioNodes(
  [sinkVisible, sinkHidden, micRaw, micVirtualPreReady, playbackVisible, playbackHidden, recordingVisible, recordingHidden, peakMonitor],
  hints,
  virtualOutputs
)
assert.deepEqual(withHintsPreReady.sinks.map(n => n.name), ['alsa_output.speakers'])
assert.deepEqual(withHintsPreReady.sources.map(n => n.name), ['platform_virtual_mic'])
assert.deepEqual(withHintsPreReady.playbackStreams.map(n => n.name), ['firefox'])
assert.deepEqual(withHintsPreReady.recordingStreams.map(n => n.name), ['obs_rec'])
assert.deepEqual(
  Model.uniqueRecordingStreamLabels(Model.microphoneRecordingStreams(withHintsPreReady.recordingStreams)),
  ['OBS']
)

// When replacement virtual source is absent, raw mic reappears.
const withoutReplacement = Model.classifyAudioNodes([micRaw], hints, virtualOutputs)
assert.deepEqual(withoutReplacement.sources.map(n => n.name), ['alsa_input.raw'])

// ---------------------------------------------------------------------------
// 3. virtualInputState, usableInputNode, isMutableAudioNode, levels & balance
// ---------------------------------------------------------------------------

assert.equal(Model.virtualInputState(micVirtualPreReady, virtualOutputs), null, 'unready virtual node must not report audio state yet')
assert.equal(Model.virtualInputState(micVirtualReady, null), null)
assert.equal(Model.virtualInputState(micRaw, virtualOutputs), null, 'typed nodes must not use virtualInputState')
assert.equal(Model.virtualInputState(micVirtualReady, virtualOutputs).volume, 0.8)

assert.equal(Model.usableInputNode(micVirtualReady, null), false, 'untyped virtual node requires native outputs backing')
assert.equal(Model.usableInputNode(micVirtualReady, null, virtualOutputs), true)
assert.equal(Model.isMutableAudioNode([micVirtualReady], micVirtualReady), false)
assert.equal(Model.isMutableAudioNode([micVirtualReady], micVirtualReady, virtualOutputs), true)
assert.equal(Model.isMutableAudioNode([micVirtualReady, micVirtualReady], micVirtualReady, virtualOutputs), false,
  'duplicate virtual node id must fail closed')

assert.equal(Model.readNodeVolume(micVirtualReady, virtualOutputs), 0.8)
assert.equal(Model.readNodeMuted(micVirtualReady, true, virtualOutputs), false)
assert.equal(Model.inputPeakSupported(micVirtualReady), false, 'untyped virtual source must not enable PwNodePeakMonitor')

// Stereo balance works on stereo virtual inputs and reports unavailable on mono virtual inputs.
const stereoBal = Model.nodeStereoBalance(micVirtualReady, 3, 4, virtualOutputs)
assert.equal(stereoBal.available, true)
assert(Math.abs(stereoBal.value - 0.5) < 1e-9)

const monoOutputs = {
  virtualInputs: {
    '4': {
      id: 4, serial: '104', name: 'platform_virtual_mic', generation: 'g1',
      volume: 0.6, muted: true, volumes: [0.6], channels: [2], channelCount: 1, known: true
    }
  }
}
assert.equal(Model.readNodeMuted(micVirtualReady, false, monoOutputs), true)
assert.deepEqual(Model.nodeStereoBalance(micVirtualReady, 3, 4, monoOutputs), { available: false, value: 0 })

// Stale serial, wrong name, or known:false are rejected.
assert.equal(Model.virtualInputState(micVirtualReady, {
  virtualInputs: { '4': { ...virtualOutputs.virtualInputs['4'], serial: '999' } }
}), null)
assert.equal(Model.virtualInputState(micVirtualReady, {
  virtualInputs: { '4': { ...virtualOutputs.virtualInputs['4'], name: 'other_mic' } }
}), null)
assert.equal(Model.virtualInputState(micVirtualReady, {
  virtualInputs: { '4': { ...virtualOutputs.virtualInputs['4'], name: '' } }
}), null)
assert.equal(Model.virtualInputState(micVirtualReady, {
  virtualInputs: { '4': { ...virtualOutputs.virtualInputs['4'], known: false } }
}), null)

// ---------------------------------------------------------------------------
// 4. Panel.qml & AdvancedAudio.qml handlers with untyped virtual input
// ---------------------------------------------------------------------------

{
  const panelSource = fs.readFileSync(require.resolve('../qml/panels/Panel.qml'), 'utf8')
  const requests = []
  const levels = []
  const context = {
    Model,
    nodes: [sinkVisible, micVirtualReady],
    sink: sinkVisible,
    volumeSink: sinkVisible,
    source: micVirtualReady,
    inputLoopbacks: {},
    outputState: virtualOutputs,
    outputVolumeMaximum: 1,
    focusSection: 'input',
    selectedIndex: -1,
    nodeGeneration: 'g1',
    defaultOutputError: '',
    defaultInputError: '',
    interactionError: '',
    defaultSetPending: false,
    masterMutePending: false,
    pendingStreamRoute: null,
    streamOutputMenuOpen: false,
    sceneController: { busy: false },
    rulesStore: { busy: false },
    interactionErrorTimer: { restart() {}, stop() {} },
    audioService: {
      ready: true,
      busy: false,
      transactionBusy: false,
      snapshot: { generation: 'g1' },
      identityForNode(n) { return n && context.nodes.includes(n) ? { generation: 'g1', id: n.id, serial: Model.nodeSerial(n) } : null },
      request(method, params, callback) { requests.push({ method, params, callback }) },
      changeNode(n, patch) { levels.push({ node: n, patch }); return context.nodes.includes(n) }
    }
  }
  context.root = context
  vm.createContext(context)
  for (const match of panelSource.matchAll(/^  function \w+\([^\n]*\) \{[\s\S]*?^  \}/gm))
    vm.runInContext(match[0], context)
  for (const [kind, name] of [
    ['bool', 'routeMutationBusy'],
    ['bool', 'directDeviceMutationBusy'],
    ['bool', 'inputPeakSupported'],
    ['real', 'inputVolume'],
    ['bool', 'inputMuted'],
    ['bool', 'hasInput']
  ]) {
    const expr = panelSource.match(new RegExp('readonly property ' + kind + ' ' + name + ': ([^\\n]*(?:\\n    [^\\n]*)*)'))[1]
    Object.defineProperty(context, name, { get: () => vm.runInContext(expr, context) })
  }

  assert.equal(context.usableInputNode(micVirtualReady), true)
  assert.equal(context.mutableAudioNode(micVirtualReady), true)
  assert.equal(context.hasInput, true)
  assert.equal(context.inputPeakSupported, false)
  assert.equal(context.inputVolume, 0.8)
  assert.equal(context.inputMuted, false)

  assert.equal(context.setAudioNodeVolume(micVirtualReady, 0.55, 1), true)
  assert.equal(levels.at(-1).node, micVirtualReady)
  assert.deepEqual({ ...levels.at(-1).patch }, { volume: 0.55 })

  context.toggleInputMute()
  assert.equal(levels.at(-1).node, micVirtualReady)
  assert.deepEqual({ ...levels.at(-1).patch }, { muted: true })

  context.outputState = monoOutputs
  assert.equal(context.inputMuted, true)
  assert.equal(context.inputVolume, 0.6)
  context.toggleInputMute()
  assert.equal(levels.at(-1).node, micVirtualReady)
  assert.deepEqual({ ...levels.at(-1).patch }, { muted: false })

  assert.equal(context.setDefaultSource(micVirtualReady), true)
  assert.equal(requests.length, 1)
  assert.equal(requests[0].method, 'default.set')
  assert.deepEqual({ ...requests[0].params.identity }, { generation: 'g1', id: 4, serial: '104' })
}

{
  const advSource = fs.readFileSync(require.resolve('../qml/panels/AdvancedAudio.qml'), 'utf8')
  const context = {
    Model,
    PwAudioChannel: { FrontLeft: 3, FrontRight: 4 },
    pipewireNodes: [micVirtualReady],
    svcOutputs: virtualOutputs
  }
  context.root = context
  vm.createContext(context)
  for (const name of ['mutableAudioNode', 'balanceFor']) {
    const match = advSource.match(new RegExp(`^  function ${name}\\([^\\n]*\\) \\{[\\s\\S]*?^  \\}`, 'm'))
      || advSource.match(new RegExp(`^  function ${name}\\([^\\n]*\\) \\{[^\\n]*\\}`, 'm'))
    assert(match, `missing ${name} in AdvancedAudio.qml`)
    vm.runInContext(match[0], context)
  }

  assert.equal(context.mutableAudioNode(micVirtualReady), true)
  const bal = context.balanceFor(micVirtualReady)
  assert.equal(bal.available, true)
  assert(Math.abs(bal.value - 0.5) < 1e-9)

  context.svcOutputs = monoOutputs
  assert.deepEqual({ ...context.balanceFor(micVirtualReady) }, { available: false, value: 0 })
}

console.log('PASS: platform audio hints and native virtual input controls')
