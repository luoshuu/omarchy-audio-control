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
assert.equal(withHintsPreReady.isPlatformHidden(sinkHidden.name), true)
assert.equal(withHintsPreReady.isPlatformHidden(micRaw.name), true)
assert.equal(withoutReplacement.isPlatformHidden(micRaw.name), false)
const replacementOnly = Model.classifyAudioNodes([micVirtualPreReady], hints, virtualOutputs)
assert.equal(replacementOnly.isPlatformHidden(micRaw.name), true, 'An absent cached microphone can also be replaced')
assert.equal(replacementOnly.isPlatformHidden(sinkHidden.name), true, 'An absent cached sink can also be hidden')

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
  let userHidden = []
  const context = {
    Model,
    AudioI18n: { t(_key, fallback) { return fallback } },
    nodes: [sinkVisible, micVirtualReady],
    cachedAudioSinks: [],
    cachedAudioSources: [],
    displayAudioSinks: [],
    displayAudioSources: [],
    preferredOutputName: '',
    preferredInputName: '',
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
    rulesStore: {
      busy: false,
      get sinks() { return context.nodeGroups.sinks },
      get sources() { return context.nodeGroups.sources },
      get playbackStreams() { return context.nodeGroups.playbackStreams },
      get recordingStreams() { return context.nodeGroups.recordingStreams },
      get routeSources() { return this.sources.filter(n => context.usableInputNode(n)) },
      rules: Model.parseAudioRules(''),
      isHidden(name) { return userHidden.includes(name) },
      isPlatformHidden(name) { return context.nodeGroups.isPlatformHidden(name) },
      nodeLabel: Model.nodeLabel
    },
    get nodeGroups() { return Model.classifyAudioNodes(this.nodes, hints, this.outputState) },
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
    ['bool', 'serviceReady'],
    ['bool', 'routeMutationBusy'],
    ['bool', 'directDeviceMutationBusy'],
    ['var', 'candidateSinks'],
    ['var', 'candidateSources'],
    ['var', 'candidateStreams'],
    ['var', 'rawAudioSinks'],
    ['var', 'rawAudioSources'],
    ['var', 'audioSinks'],
    ['var', 'audioSources'],
    ['var', 'audioStreams'],
    ['var', 'recordingStreams'],
    ['var', 'playbackRouteTargets'],
    ['var', 'recordingRouteTargets'],
    ['var', 'playbackRouteDefault'],
    ['var', 'routeTargetIndex'],
    ['var', 'streamOutputOptions'],
    ['var', 'recordingInputOptions'],
    ['var', 'activeOutputRowNode'],
    ['var', 'activeInputRowNode'],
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
  requests[0].callback({ outcome: 'applied' }, null)
  requests.length = 0

  context.outputState = virtualOutputs
  context.nodes = [sinkVisible, sinkHidden, micRaw, micVirtualReady, playbackVisible, recordingVisible]
  context.sink = sinkHidden
  context.source = micRaw
  // The display snapshots may still hold the old rows while the mixer refreshes.
  context.displayAudioSinks = [sinkHidden, sinkVisible]
  context.displayAudioSources = [micRaw, micVirtualReady]
  assert.deepEqual(Array.from(context.audioSinks), [sinkVisible])
  assert.deepEqual(Array.from(context.audioSources), [micVirtualReady])
  assert.equal(context.activeOutputRowNode, null)
  assert.equal(context.activeInputRowNode, null)
  context.preferredInputName = micVirtualReady.name
  assert.equal(context.activeInputRowNode, micVirtualReady)
  assert.equal(context.setDefaultSink(sinkHidden), false, 'A stale row cannot select a platform-hidden output')
  assert.equal(context.setDefaultSource(micRaw), false, 'A stale row cannot select a replaced input')

  assert.deepEqual(Array.from(context.streamOutputOptions, o => o.value), ['default:102', 'override:101'])
  assert.deepEqual(Array.from(context.recordingInputOptions, o => o.value), ['default:103', 'override:104'])
  for (const [stream, device, direction] of [
    [playbackVisible, sinkHidden, 'playback'],
    [recordingVisible, micRaw, 'recording']
  ]) {
    const serial = Model.nodeSerial(device)
    assert.equal(context.setStreamRoute(stream, 'override:' + serial, direction), false)
    assert.equal(context.interactionError, 'That application or device just changed; retry in a moment')
    const before = requests.length
    context.setStreamRoute(stream, 'default:' + serial, direction)
    assert.equal(requests.length, before + 1)
    const { method, params, callback } = requests.at(-1)
    assert.equal(method, 'route.set')
    assert.deepEqual({ ...params.target }, { generation: 'g1', id: device.id, serial })
    assert.equal(params.mode, 'default')
    callback({ outcome: 'applied' }, null)
  }

  context.cachedAudioSinks = [sinkHidden]
  context.cachedAudioSources = [micRaw]
  context.nodes = [sinkHidden, micVirtualPreReady, playbackVisible, recordingVisible]
  assert.equal(context.audioSinks.length, 0, 'The output cache must not restore a hidden node')
  assert.equal(context.audioSources.length, 0, 'The input cache must not restore a replaced node')
  const onlyFollow = context.streamOutputOptions
  assert.deepEqual(Array.from(onlyFollow, o => o.value), ['default:102'])
  assert.equal(Model.streamCanChangeDestination(onlyFollow, '102', 'override'), true)
  assert.equal(Model.streamCanChangeDestination(onlyFollow, '102', 'default'), false)

  const duplicate = { ...sinkVisible, properties: { 'object.serial': '102' } }
  const ambiguous = [sinkHidden, duplicate, playbackVisible]
  context.nodes = ambiguous
  assert.deepEqual(Array.from(context.streamOutputOptions), [], 'The graph has two nodes with the same serial')
  assert.equal(context.setStreamRoute(playbackVisible, 'default:102', 'playback'), false)
  assert.equal(context.interactionError, 'The audio destination is ambiguous; retry in a moment')
  assert.equal(requests.length, 2)

  const sameName = { ...sinkHidden, id: 8, properties: { 'object.serial': '108' } }
  context.nodes = [sinkHidden, sameName, playbackVisible]
  assert.deepEqual(Array.from(context.streamOutputOptions), [], 'Hidden names must be unique across the graph')
  assert.equal(context.setStreamRoute(playbackVisible, 'default:102', 'playback'), false)
  assert.equal(context.interactionError, 'The audio destination is ambiguous; retry in a moment')
  assert.equal(requests.length, 2)

  context.nodes = [sinkVisible, sinkHidden, micRaw, playbackVisible, recordingVisible]
  context.sink = sinkVisible
  assert.equal(context.setStreamRoute(playbackVisible, 'default:102', 'playback'), false,
    'A former default cannot satisfy a stale Follow default request')
  assert.equal(requests.length, 2)
  assert.deepEqual(Array.from(context.audioSources), [micRaw], 'The replaced input returns once the replacement leaves')
  assert.deepEqual(Array.from(context.recordingInputOptions, o => o.value), ['default:103', 'override:103'])

  userHidden = [sinkVisible.name]
  assert.equal(context.audioSinks.length, 0)
  assert.equal(context.activeOutputRowNode, sinkVisible, 'User-hidden defaults keep their compact summary behavior')
  assert.deepEqual(Array.from(context.streamOutputOptions, o => o.value), ['default:101'])
}

{
  const controllerSource = fs.readFileSync(require.resolve('../qml/routing/AudioRulesController.qml'), 'utf8')
  const groupAvailability = controllerSource.match(/^  function outputGroupAvailable\([^\n]*\) \{[\s\S]*?^  \}/m)[0]
  const groupId = '0123456789abcdef'
  const group = { sink: 'omarchy_audio_group_' + groupId, members: ['speaker_a', 'speaker_b'] }
  const managed = {
    name: group.sink, isSink: true, ready: true,
    properties: {
      'application.id': 'ssupt.audio-control', 'node.virtual': 'true', 'omarchy.audio.group.id': groupId,
      'object.serial': '111'
    }
  }
  let visibleMembers = group.members
  const outputGroupAvailable = vm.runInNewContext(groupAvailability + '\noutputGroupAvailable', {
    Model,
    groupMembers: g => g?.members ?? [],
    liveInfo: () => ({ count: 0 }),
    physInfo: name => ({ count: Number(visibleMembers.includes(name)) }),
    isPlatformHidden: name => name === group.sink
  })
  assert.equal(outputGroupAvailable(group, managed), true, 'A hidden, healthy managed group can be followed')
  const duplicate = { ...managed, properties: { ...managed.properties, 'object.serial': '112' } }
  assert.deepEqual(Model.streamOutputOptions([], managed, null, null, Model.routeTargetIndex([managed, duplicate])),
    [], 'Two managed sinks with the same name cannot be offered as a default')
  assert.equal(outputGroupAvailable(group), false, 'A hidden group is unavailable for explicit selection')
  assert.equal(outputGroupAvailable(group, { ...managed, properties: {} }), false, 'Group ownership remains required')
  visibleMembers = ['speaker_a']
  assert.equal(outputGroupAvailable(group, managed), false, 'Group members must remain available')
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
