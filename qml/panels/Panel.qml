import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import Quickshell
import Quickshell.Services.Mpris
import Quickshell.Services.Pipewire
import qs.Ui
import qs.Commons
import qs.Commons as Commons
import "../core"
import "../core/Model.js" as Model
import "../components"
import "../routing"
import "../scenes"

Panel {
  id: root
  moduleName: "omarchy.audio"
  ipcTarget: "omarchy.audio"

  readonly property alias rulesStore: rulesStore
  property var service: null
  property var registeredAudioService: null
  readonly property var audioService: service ? service : (bar && bar.shell ? bar.shell.serviceFor("ssupt.audio-control") : null)
  readonly property bool activeMonitor: !!bar && bar.activeMonitor === true
  readonly property bool serviceReady: !!audioService && audioService.ready
  readonly property var nodes: audioService ? audioService.pipewireNodes : (Pipewire.nodes ? Pipewire.nodes.values : [])
  readonly property var outputState: serviceReady && audioService ? audioService.outputs : null
  readonly property var sink: Model.outputDefaultNode(nodes, Pipewire.defaultAudioSink, outputState)
  readonly property var rawSource: Pipewire.defaultAudioSource
  readonly property var inputLoopbacks: serviceReady && audioService ? audioService.inputLoopbacks : null
  readonly property var source: usableInputNode(rawSource) && mutableAudioNode(rawSource) ? rawSource : null
  readonly property bool inputPeakSupported: !!source && !!source.audio && Model.inputPeakSupported(source)
  readonly property var mprisPlayers: Mpris.players ? Mpris.players.values : []
  readonly property var appLibrary: bar && bar.shell ? bar.shell.appLibrary : null
  readonly property var mediaService: bar && bar.shell ? bar.shell.firstPartyServiceFor("omarchy.media") : null
  readonly property var activeMediaPlayer: mediaService && mediaService.activePlayer
    ? mediaService.activePlayer : Model.pickActiveMprisPlayer(mprisPlayers, candidateStreams)
  readonly property bool outputOverdrive: !!audioService && audioService.outputOverdrive
  readonly property bool compactDevices: !!audioService && audioService.compactDevices
  readonly property bool wheelAdjustsSliders: !!audioService && audioService.wheelAdjustsSliders
  readonly property bool audioControlSettingsLoaded: !!audioService && audioService.settingsLoaded
  readonly property var audioScenes: audioService ? audioService.scenes : []
  readonly property real outputVolumeMaximum: outputOverdrive ? 1.5 : 1.0
  readonly property var candidateSinks: rulesStore.sinks
  readonly property var candidateSources: rulesStore.sources
  readonly property var candidateStreams: rulesStore.playbackStreams
  readonly property var rawAudioSinks: buildDeviceList(candidateSinks, sink, true)
  readonly property var rawAudioSources: buildDeviceList(candidateSources, source, false)
  readonly property var audioSinks: rawAudioSinks.length ? rawAudioSinks : cachedAudioSinks.filter(n => allowDevice(n, true))
  readonly property var audioSources: rawAudioSources.length ? rawAudioSources : cachedAudioSources.filter(n => allowDevice(n, false))
  readonly property var audioStreams: Model.readyAudioNodes(candidateStreams)
  readonly property var recordingStreams: Model.readyAudioNodes(rulesStore.recordingStreams)
  readonly property var activeRecordingLabels: audioService ? audioService.activeRecordingLabels
    : Model.uniqueRecordingStreamLabels(Model.microphoneRecordingStreams(recordingStreams), AudioI18n)
  readonly property int recordingApplicationCount: activeRecordingLabels.length
  readonly property var prefsStore: audioService && audioService.stores.preferences
    ? audioService.stores.preferences : Model.parseAudioPreferences("")
  readonly property string preferredOutputName: Model.preferredAudioNodeName(prefsStore, "output", sink, audioSinks)
  readonly property string preferredInputName: Model.preferredAudioNodeName(prefsStore, "input", source, audioSources)
  readonly property var playbackRouteTargets: candidateSinks.filter(n => allowDevice(n, true))
    .sort(Model.deviceSortComparator(rulesStore.rules.devices.favorites))
  readonly property var recordingRouteTargets: rulesStore.routeSources.filter(n => !rulesStore.isHidden(Model.nodeName(n)))
    .sort(Model.deviceSortComparator(rulesStore.rules.devices.favorites))
  readonly property var playbackRouteDefault: outputSinkRouteAvailable(sink, true) ? sink : null
  readonly property var routeTargetIndex: Model.routeTargetIndex(nodes)
  readonly property var streamOutputOptions: Model.streamOutputOptions(
    playbackRouteTargets, playbackRouteDefault,
    n => Model.isOutputGroupSink(n) ? AudioI18n.tf("common.outputGroupLabel", rulesStore.nodeLabel(n)) : rulesStore.nodeLabel(n),
    AudioI18n, routeTargetIndex)
  readonly property var recordingInputOptions: Model.recordingInputOptions(
    recordingRouteTargets, source, rulesStore.nodeLabel, AudioI18n, routeTargetIndex)
  readonly property var volumeSink: Model.outputVolumeNode(nodes, sink, outputState)
  readonly property real outputVolume: audioNodeVolume(volumeSink)
  readonly property bool outputMuted: mutableAudioNode(volumeSink) && Model.readNodeMuted(volumeSink, false)
  readonly property real inputVolume: audioNodeVolume(source)
  readonly property bool inputMuted: mutableAudioNode(source) && Model.readNodeMuted(source, false, outputState)
  readonly property bool hasOutput: mutableAudioNode(volumeSink)
  readonly property bool hasInput: mutableAudioNode(source)
  readonly property string nodeGeneration: audioService && audioService.snapshot.generation || ""
  readonly property bool streamOutputMenuOpen: streamOutputMenuCount > 0
  readonly property color urgent: bar ? bar.urgent : Commons.Color.urgent
  readonly property real inputPeakLevel: inputMuted ? 0 : Math.max(0, Math.min(1, Number(inputPeakMonitor.peak) || 0))
  readonly property string panelError: !serviceReady ? AudioI18n.t("service.unavailable", "Audio service is unavailable")
    : audioService.error || interactionError || defaultOutputError || defaultInputError
      || streamRouteSetError || (audioService.routes && audioService.routes.error || "") || rulesStore.error
  readonly property bool routeMutationBusy: !audioService || !audioService.ready || audioService.transactionBusy || defaultSetPending
    || masterMutePending || pendingStreamRoute !== null || rulesStore.busy
  readonly property bool directDeviceMutationBusy: !audioService || !audioService.ready || audioService.transactionBusy || sceneController.busy
    || defaultSetPending || masterMutePending
  readonly property bool sceneMutationBusy: sceneController.busy || routeMutationBusy
    || streamOutputMenuOpen
  readonly property var masterState: audioService && audioService.ready && audioService.snapshot && audioService.snapshot.master
    ? audioService.snapshot.master : null
  readonly property bool activeRecordingMuted: masterState ? masterState.recordingMuted === true : inputMuted
  readonly property bool anyAudible: masterState ? masterState.anyAudible === true : ((hasOutput && !outputMuted) || (hasInput && !inputMuted))
  readonly property bool outputDevicesExpandable: canExpandDeviceList(displayAudioSinks, sink)
  readonly property bool inputDevicesExpandable: canExpandDeviceList(displayAudioSources, source)
  readonly property bool outputDevicesCollapsed: compactDevices && (!outputDevicesExpanded || !outputDevicesExpandable) && displayAudioSinks.length > 0
  readonly property bool inputDevicesCollapsed: compactDevices && (!inputDevicesExpanded || !inputDevicesExpandable) && displayAudioSources.length > 0
  readonly property var activeOutputRowNode: activeDisplayNode(displayAudioSinks, sink, preferredOutputName)
  readonly property var activeInputRowNode: activeDisplayNode(displayAudioSources, source, preferredInputName)
  readonly property var visibleSections: ["scenes", "output", "input", "streams", "recording"].filter(
    s => s === "output" || sectionCount(s) > 0 || (s === "input" && hasInput))
  readonly property var _displayDeps: [audioSinks, audioSources, audioStreams, recordingStreams]
  readonly property var _limitDeps: [audioControlSettingsLoaded, outputOverdrive, candidateStreams, volumeSink, directDeviceMutationBusy]
  readonly property string recordingTooltip: {
    let i18n = typeof AudioI18n !== "undefined" ? AudioI18n : null
    let activeRecording = recordingApplicationCount > 0
    let canMuteMicrophone = activeRecording
      ? (masterState ? masterState.hasInput === true : hasInput) : hasInput
    let microphoneCurrentlyMuted = activeRecording ? activeRecordingMuted : inputMuted
    let microphoneAction = canMuteMicrophone
      ? (microphoneCurrentlyMuted
        ? (i18n ? i18n.t("tooltip.middleClickUnmuteMic", "Middle-click to unmute microphone") : "Middle-click to unmute microphone")
        : (i18n ? i18n.t("tooltip.middleClickMuteMic", "Middle-click to mute microphone") : "Middle-click to mute microphone")) : ""
    if (!activeRecording) {
      let pct = Math.round(outputVolume * 100)
      let outputStatus = !hasOutput ? (i18n ? i18n.t("output.unavailable", "Output unavailable") : "Output unavailable")
        : outputMuted ? (i18n ? i18n.t("tooltip.outputMuted", "Output muted") : "Output muted")
        : (i18n ? i18n.tf("tooltip.outputPercent", i18n.formatNumber(pct)) : "Output " + pct + "%")
      return microphoneAction === "" ? outputStatus : outputStatus + "\n" + microphoneAction
    }
    let access = recordingApplicationCount === 1
      ? (i18n ? i18n.tf("tooltip.micAccessSingle", activeRecordingLabels[0]) : "Microphone access · " + activeRecordingLabels[0])
      : (i18n ? i18n.tnf("tooltip.micAccessMultiple", recordingApplicationCount,
          i18n.formatNumber(recordingApplicationCount), activeRecordingLabels.join(", "))
        : "Microphone access by " + recordingApplicationCount + " apps\n" + activeRecordingLabels.join(", "))
    let state = activeRecordingMuted
      ? (i18n ? i18n.t("tooltip.micMuted", "Microphone muted") : "Microphone muted")
      : (inputClipping
        ? (i18n ? i18n.t("tooltip.micClipping", "Microphone clipping") : "Microphone clipping")
        : (i18n ? i18n.t("tooltip.micInUse", "Microphone in use") : "Microphone in use"))
    let detail = microphoneAction === "" ? state
      : (i18n ? i18n.tf("tooltip.stateWithAction", state, microphoneAction) : state + " · " + microphoneAction)
    return access + "\n" + detail
  }

  property var cachedAudioSinks: []
  property var cachedAudioSources: []
  property var displayAudioSinks: []
  property var displayAudioSources: []
  property var displayAudioStreams: []
  property var displayRecordingStreams: []
  property bool outputDevicesExpanded: false
  property bool inputDevicesExpanded: false
  property string sceneFeedback: ""
  property bool sceneFeedbackIsError: false
  property real inputPeakHold: 0
  property bool inputClipping: false
  property int streamOutputMenuCount: 0
  property string streamRouteSetError: ""
  property string defaultOutputError: ""
  property string defaultInputError: ""
  property string interactionError: ""
  property var pendingStreamRoute: null
  property bool defaultSetPending: false
  property bool masterMutePending: false
  property real wheelAccumulator: 0
  property string focusSection: "output"
  property int selectedIndex: -1
  property bool cursorActive: false
  property int headerIndex: 1

  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  onAudioServiceChanged: syncQuickPanelRegistration(audioService)
  on_LimitDepsChanged: enforceOutputVolumeLimit()
  on_DisplayDepsChanged: if (opened) audioModelRefreshTimer.restart()
  onRawAudioSinksChanged: if (rawAudioSinks.length) cachedAudioSinks = rawAudioSinks
  onRawAudioSourcesChanged: if (rawAudioSources.length) cachedAudioSources = rawAudioSources
  onCompactDevicesChanged: {
    outputDevicesExpanded = inputDevicesExpanded = false
    clampCursor()
  }
  onOutputDevicesExpandableChanged: if (!outputDevicesExpandable) outputDevicesExpanded = false
  onInputDevicesExpandableChanged: if (!inputDevicesExpandable) inputDevicesExpanded = false
  onOutputDevicesCollapsedChanged: clampCursor()
  onInputDevicesCollapsedChanged: clampCursor()
  onInputPeakLevelChanged: {
    if (inputPeakLevel > inputPeakHold) {
      inputPeakHold = inputPeakLevel
      inputPeakHoldTimer.restart()
    }
    if (inputPeakLevel >= 0.98) {
      inputClipping = true
      inputClippingTimer.restart()
    }
  }
  onInputMutedChanged: if (inputMuted) {
    inputPeakHold = 0
    inputClipping = false
  }
  onOpenedChanged: {
    if (!opened) {
      streamOutputMenuCount = 0
      outputDevicesExpanded = inputDevicesExpanded = false
      return audioModelRefreshTimer.stop()
    }
    if (audioService && audioService.quickPanelOpened) audioService.quickPanelOpened()
    if (appLibrary && appLibrary.refreshIcons) appLibrary.refreshIcons()
    audioModelRefreshTimer.restart()
    focusSection = "output"
    headerIndex = 1
    selectedIndex = -1
    cursorActive = false
    Qt.callLater(() => Model.scrollToItem(scrollArea, panelColumn, 0, 0, true))
  }
  Component.onCompleted: syncQuickPanelRegistration(audioService)
  Component.onDestruction: syncQuickPanelRegistration(null)

  function tr(key, fallback) {
    return typeof AudioI18n !== "undefined" ? AudioI18n.t(key, fallback) : fallback
  }
  function toggleQuickMixer() {
    root.toggle()
    return true
  }
  function syncQuickPanelRegistration(next) {
    if (registeredAudioService && registeredAudioService !== next && registeredAudioService.unregisterQuickPanel)
      registeredAudioService.unregisterQuickPanel(root)
    registeredAudioService = next
    if (registeredAudioService && registeredAudioService.registerQuickPanel)
      registeredAudioService.registerQuickPanel(root)
  }
  function usableInputNode(node) {
    return Model.usableInputNode(node, root.inputLoopbacks, root.outputState)
  }
  function outputSinkRouteAvailable(node, followingDefault) {
    let name = Model.nodeName(node)
    let avail = serviceReady && audioService && audioService.outputs ? audioService.outputs.availability || ({}) : ({})
    if (!name || Model.mapValue(avail, name, true) === false) return false
    if (!Model.isOutputGroupSink(name)) return true
    let g = rulesStore.groupForSink(name)
    return !!g && rulesStore.outputGroupAvailable(g, followingDefault ? node : null)
  }
  function allowDevice(node, isOut) {
    let name = Model.nodeName(node)
    return name !== "" && !rulesStore.isPlatformHidden(name) && !rulesStore.isHidden(name)
      && (isOut ? outputSinkRouteAvailable(node) : (usableInputNode(node) && mutableAudioNode(node)))
  }
  function buildDeviceList(candidates, current, isOut) {
    let list = candidates.filter(c => allowDevice(c, isOut))
    let curName = Model.nodeName(current)
    if (curName !== "" && !rulesStore.isPlatformHidden(curName) && !rulesStore.isHidden(curName)
        && (isOut || (usableInputNode(current) && mutableAudioNode(current))) && !list.includes(current))
      list.unshift(current)
    return list.slice().sort(Model.deviceSortComparator(rulesStore.rules.devices.favorites))
  }
  function activeDisplayNode(list, liveDefault, preferredName) {
    let liveName = Model.nodeName(liveDefault)
    if (liveDefault && !rulesStore.isPlatformHidden(liveName))
      return list.find(n => n === liveDefault || (liveName !== "" && Model.nodeName(n) === liveName)) || liveDefault
    return preferredName !== "" && !rulesStore.isPlatformHidden(preferredName)
      ? (list.find(n => Model.nodeName(n) === preferredName) || null) : null
  }
  function canExpandDeviceList(list, liveDefault) {
    return list.length > 1 || (list.length === 1 && list[0] !== liveDefault
      && Model.nodeName(list[0]) !== Model.nodeName(liveDefault))
  }
  function toggleDeviceList(section) {
    let isOut = section === "output"
    if (!isOut && section !== "input") return false
    let expanding = isOut ? !outputDevicesExpanded : !inputDevicesExpanded
    if (expanding && !(isOut ? outputDevicesExpandable : inputDevicesExpandable)) return false
    if (isOut) outputDevicesExpanded = expanding
    else inputDevicesExpanded = expanding
    claimCursor(section, expanding
      ? Math.max(0, (isOut ? displayAudioSinks : displayAudioSources).indexOf(isOut ? activeOutputRowNode : activeInputRowNode)) : 0)
    return true
  }
  function rejectAudioAction(message) {
    interactionError = message
    interactionErrorTimer.restart()
    return false
  }
  function clearInteractionError() {
    interactionErrorTimer.stop()
    interactionError = ""
  }
  function mutableAudioNode(node) {
    return Model.isMutableAudioNode(nodes, node, root.outputState)
  }
  function audioNodeVolume(node) {
    return mutableAudioNode(node) ? Model.readNodeVolume(node, root.outputState) : 0
  }
  function setAudioNodeVolume(node, value, maximum) {
    let req = Number(value)
    let ceil = Number(maximum)
    if (!mutableAudioNode(node) || !isFinite(req) || !isFinite(ceil) || ceil < 0) return false
    try { return !!audioService && audioService.changeNode(node, { volume: Math.max(0, Math.min(ceil, req)) }) }
    catch (_e) { return false }
  }
  function toggleAudioNodeMute(node) {
    if (!mutableAudioNode(node)) return false
    try { return !!audioService && audioService.changeNode(node, { muted: !Model.readNodeMuted(node, false, root.outputState) }) }
    catch (_e) { return false }
  }
  function claimCursor(section, index, hdr) {
    cursorActive = true
    focusSection = section
    selectedIndex = index
    if (hdr !== undefined) headerIndex = hdr
  }
  function sectionCount(section) {
    if (section === "scenes") return audioScenes.length
    if (section === "output") return outputDevicesCollapsed ? (outputDevicesExpandable ? 1 : 0) : displayAudioSinks.length
    if (section === "input") return inputDevicesCollapsed ? (inputDevicesExpandable ? 1 : 0) : displayAudioSources.length
    if (section === "streams") return displayAudioStreams.length
    return section === "recording" ? displayRecordingStreams.length : 0
  }
  function sectionHasSlider(s) {
    return s === "output" || (s === "input" && hasInput)
  }
  function moveCursor(delta) {
    let sections = visibleSections
    if (!sections.length) return
    let enter = (sec, end) => {
      focusSection = sec
      let max = sectionCount(sec) - 1
      selectedIndex = end && max >= 0 ? max : (sectionHasSlider(sec) ? -1 : 0)
    }
    let sIdx = sections.indexOf(focusSection)
    if (focusSection === "header" || sIdx < 0) {
      if (focusSection !== "header" || delta > 0) enter(sections[0], false)
      return
    }
    let max = sectionCount(focusSection) - 1
    let floor = sectionHasSlider(focusSection) ? -1 : 0
    if (delta > 0) {
      if (selectedIndex < max) selectedIndex++
      else if (sIdx < sections.length - 1) enter(sections[sIdx + 1], false)
    } else if (selectedIndex > floor) selectedIndex--
    else if (sIdx > 0) enter(sections[sIdx - 1], true)
    else focusSection = "header"
  }
  function adjustVolume(delta) {
    let node = focusSection === "output" && selectedIndex === -1 ? volumeSink
      : focusSection === "input" && selectedIndex === -1 ? source
      : focusSection === "streams" && selectedIndex >= 0 ? displayAudioStreams[selectedIndex]
      : focusSection === "recording" && selectedIndex >= 0 ? displayRecordingStreams[selectedIndex] : null
    if (!node) return
    let max = focusSection === "input" ? 1 : (focusSection === "recording" ? 1.5 : outputVolumeMaximum)
    if (directDeviceMutationBusy) return rejectAudioAction(tr("error.busyApplying", "Audio is applying another change; retry in a moment"))
    if (!setAudioNodeVolume(node, audioNodeVolume(node) + Number(delta), max))
      return rejectAudioAction(tr("error.deviceOrAppChanged", "That device or application just changed; retry in a moment"))
    clearInteractionError()
  }
  function activateCursor() {
    if (focusSection === "header") return headerIndex === 0 ? openAdvancedAudio() : toggleAllMuted()
    if (focusSection === "scenes") return applySceneAt(selectedIndex)
    if (focusSection === "output" || focusSection === "input") {
      let isOut = focusSection === "output"
      if (selectedIndex === -1) return isOut ? toggleOutputMute() : toggleInputMute()
      if (isOut ? outputDevicesCollapsed : inputDevicesCollapsed) return toggleDeviceList(focusSection)
      let target = (isOut ? displayAudioSinks : displayAudioSources)[selectedIndex]
      if (!target) return
      if (isOut) setDefaultSink(target)
      else setDefaultSource(target)
      if (!compactDevices) return
      if (isOut) outputDevicesExpanded = false
      else inputDevicesExpanded = false
      selectedIndex = 0
    } else if ((focusSection === "streams" || focusSection === "recording") && selectedIndex >= 0) {
      let isRec = focusSection === "recording"
      let row = (isRec ? recordingStreamSection : playbackStreamSection).itemAt(selectedIndex)
      if (row && row.routeMenuAvailable) row.toggleOutputMenu()
      else if (!directDeviceMutationBusy)
        toggleAudioNodeMute((isRec ? displayRecordingStreams : displayAudioStreams)[selectedIndex])
    }
  }
  function openAdvancedAudio() {
    controller.hide()
    if (bar && bar.shell && typeof bar.shell.summon === "function")
      bar.shell.summon("ssupt.audio-control", '{"view":"advanced"}')
    else Quickshell.execDetached(["omarchy-shell", "shell", "summon", "ssupt.audio-control", '{"view":"advanced"}'])
  }
  function handleStreamPopupToggled(open) {
    streamOutputMenuCount = Math.max(0, streamOutputMenuCount + (open ? 1 : -1))
    if (!open && opened) Qt.callLater(() => { if (root.opened) keyCatcher.forceActiveFocus() })
  }
  function refreshDisplayAudioModels() {
    if (!opened) return
    let sig = list => JSON.stringify(list.map((n, i) => {
      try { return n ? [Model.nodeSerial(n), Model.nodeObjectId(n), Model.nodeName(n), n.isSink === true, n.isStream === true] : null }
      catch (_e) { return ["vanished", i] }
    }))
    let secs = [
      ["displayAudioSinks", audioSinks, outputSection], ["displayAudioSources", audioSources, inputSection],
      ["displayAudioStreams", audioStreams, playbackStreamSection], ["displayRecordingStreams", recordingStreams, recordingStreamSection]
    ]
    for (let [prop, src, sec] of secs) {
      let next = Model.listSnapshot(src)
      if (sig(root[prop]) !== sig(next)) root[prop] = next
      sec.syncModel()
    }
    clampCursor()
  }
  function clearDisplayAudioModels() {
    audioModelRefreshTimer.stop()
    displayAudioSinks = displayAudioSources = displayAudioStreams = displayRecordingStreams = []
    streamRouteSetError = ""
  }
  function streamSerial(node) {
    return Model.uniqueNodeSerial(Model.isRecordingStream(node) ? recordingStreams : audioStreams, node)
  }
  function lookupRoute(node, key) {
    let serial = streamSerial(node)
    if (serial === "") return null
    if (pendingStreamRoute && pendingStreamRoute.stream === serial)
      return { target: pendingStreamRoute.target, mode: pendingStreamRoute.mode }
    let route = Model.mapValue(audioService && audioService.routes ? audioService.routes[key] : null, serial, null)
    return route && typeof route === "object" ? route : null
  }
  function outcomeError(res, err) {
    return err ? err.message : (res && res.outcome === "persistence_failed" ? res.message : "")
  }
  function streamRoute(node) {
    return lookupRoute(node, "playback")
  }
  function setStreamRoute(node, optionValue, direction) {
    let serial = streamSerial(node)
    let route = Model.parseStreamOutputOption(optionValue)
    if (serial === "" || route.sink === "" || route.mode === "")
      return rejectAudioAction(tr("error.appOrDeviceChanged", "That application or device just changed; retry in a moment"))
    if (sceneController.busy || routeMutationBusy)
      return rejectAudioAction(tr("error.busyApplying", "Audio is applying another change; retry in a moment"))
    let recording = direction === "recording"
    let target = null
    if (route.mode === "default") {
      let liveDefault = recording ? source : playbackRouteDefault
      if (Model.nodeSerial(liveDefault) === route.sink) target = liveDefault
    } else {
      target = (recording ? recordingRouteTargets : playbackRouteTargets).find(t => Model.nodeSerial(t) === route.sink)
    }
    if (target && Model.routeTargetSerial(target, routeTargetIndex) !== route.sink)
      return rejectAudioAction(tr("error.ambiguousDestination", "The audio destination is ambiguous; retry in a moment"))
    let identity = audioService.identityForNode(node)
    let targetId = audioService.identityForNode(target)
    if (!identity || !targetId)
      return rejectAudioAction(tr("error.appOrDeviceChanged", "That application or device just changed; retry in a moment"))
    clearInteractionError()
    streamRouteSetError = ""
    pendingStreamRoute = { direction, stream: serial, target: route.sink, mode: route.mode }
    audioService.request("route.set", { identity, target: targetId, mode: route.mode }, (res, err) => {
      root.pendingStreamRoute = null
      root.streamRouteSetError = root.outcomeError(res, err)
    }, { timeout: 45000 })
  }
  function ensureCursorVisible(item) {
    let flick = scrollArea ? scrollArea.contentItem : null
    let small = !flick || Math.max(0, (flick.contentHeight || 0) - flick.height) <= Style.space(24)
    Model.scrollToItem(scrollArea, item, 6, 6, small || (focusSection === "output" && selectedIndex === -1))
  }
  function clampCursor() {
    let sections = visibleSections
    if (!sections.length || focusSection === "header") return
    if (!sections.includes(focusSection)) {
      focusSection = sections[0]
      selectedIndex = sectionHasSlider(focusSection) ? -1 : 0
      return
    }
    let floor = sectionHasSlider(focusSection) ? -1 : 0
    selectedIndex = Math.max(floor, Math.min(Math.max(floor, sectionCount(focusSection) - 1), selectedIndex))
  }
  function outputIcon(volume) {
    if (!hasOutput) return ""
    if (Model.isHeadphones(sink)) return "󰋋"
    if (outputMuted) return ""
    let v = volume === undefined ? outputVolume : volume
    return v >= 0.67 ? "" : (v >= 0.34 ? "" : (v > 0 ? "" : ""))
  }
  function outputVolumeName(volume, muted) {
    let i18n = typeof AudioI18n !== "undefined" ? AudioI18n : null
    return hasOutput ? Model.outputVolumeName(volume, muted, i18n) : tr("output.unavailable", "Output unavailable")
  }
  function clampVolumeFor(node, value, max, fallback) {
    let req = Number(value)
    if (directDeviceMutationBusy || !mutableAudioNode(node) || !isFinite(req)) return fallback
    let vol = Math.max(0, Math.min(max, req))
    return setAudioNodeVolume(node, vol, max) ? vol : fallback
  }
  function setOutputVolume(v) {
    return clampVolumeFor(volumeSink, v, outputVolumeMaximum, outputVolume)
  }
  function enforceOutputVolumeLimit() {
    if (!audioControlSettingsLoaded || (audioService && audioService.storeErrors && audioService.storeErrors.settings)
        || outputOverdrive || directDeviceMutationBusy) return
    if (outputVolume > 1) setOutputVolume(1)
    for (let s of candidateStreams) if (audioNodeVolume(s) > 1) setAudioNodeVolume(s, 1, 1)
  }
  function toggleSectionMute(node, key, fallback) {
    if (directDeviceMutationBusy) return rejectAudioAction(tr("error.busyApplying", "Audio is applying another change; retry in a moment"))
    if (!toggleAudioNodeMute(node)) return rejectAudioAction(tr(key, fallback))
    clearInteractionError()
  }
  function toggleOutputMute() {
    return toggleSectionMute(volumeSink, "error.outputChanged", "That output just changed; retry in a moment")
  }
  function toggleInputMute() {
    return toggleSectionMute(source, "error.microphoneChanged", "That microphone just changed; retry in a moment")
  }
  function requestMasterMute(params, fallbackError) {
    if (directDeviceMutationBusy) return rejectAudioAction(tr("error.busyApplying", "Audio is applying another change; retry in a moment"))
    if (!audioService || !audioService.ready || nodeGeneration === "")
      return rejectAudioAction(tr("error.serviceUnavailableRetry", "Audio service is unavailable; retry in a moment"))
    clearInteractionError()
    masterMutePending = true
    audioService.request("audio.mute_all", params, (_r, failure) => {
      root.masterMutePending = false
      if (failure) root.rejectAudioAction(failure.message || fallbackError)
    }, { timeout: 15000 })
    return true
  }
  function toggleBarInputMute() {
    if (recordingApplicationCount > 0 && masterState && masterState.hasInput === true)
      return requestMasterMute({ generation: nodeGeneration, muted: !activeRecordingMuted, scope: "inputs" },
        tr("error.microphoneChanged", "That microphone just changed; retry in a moment"))
    return toggleInputMute()
  }
  function toggleAllMuted() {
    return requestMasterMute({ generation: nodeGeneration, muted: anyAudible },
      tr("error.deviceChangedCheckMute", "An audio device just changed; check its mute state and retry"))
  }
  function setDefaultDevice(node, previous, direction) {
    if (rulesStore.isPlatformHidden(Model.nodeName(node)) || !mutableAudioNode(node))
      return rejectAudioAction(tr("error.deviceChangedWait", "That device just changed; wait a moment and retry"))
    if (sceneController.busy || routeMutationBusy)
      return rejectAudioAction(tr("error.busyApplying", "Audio is applying another change; retry in a moment"))
    let identity = audioService.identityForNode(node)
    if (!identity) return rejectAudioAction(tr("error.snapshotStale", "Device snapshot is stale; wait a moment and retry"))
    let previousId = previous ? audioService.identityForNode(previous) : null
    clearInteractionError()
    if (direction === "output") defaultOutputError = ""
    else defaultInputError = ""
    defaultSetPending = true
    audioService.request("default.set", { identity, previous: previousId }, (res, err) => {
      root.defaultSetPending = false
      let msg = root.outcomeError(res, err)
      if (direction === "output") root.defaultOutputError = msg
      else root.defaultInputError = msg
    }, { timeout: 45000 })
    return true
  }
  function setDefaultSink(node) {
    return setDefaultDevice(node, sink, "output")
  }
  function setDefaultSource(node) {
    return setDefaultDevice(node, source, "input")
  }
  function streamIconSource(node) {
    let name = Model.streamIconName(node, mprisPlayers, displayAudioStreams)
    if (!name) return ""
    return Quickshell.iconPath(name, true) || (appLibrary && appLibrary.iconIndex && Model.mapValue(appLibrary.iconIndex, name, null)
      && typeof appLibrary.iconSource === "function" ? appLibrary.iconSource(name) : "")
  }
  function showSceneFeedback(text, isError) {
    sceneFeedback = text
    sceneFeedbackIsError = isError
    sceneFeedbackTimer.restart()
  }
  function applySceneAt(index) {
    let scene = index >= 0 ? audioScenes[index] : null
    if (!scene) return
    if (sceneMutationBusy) return showSceneFeedback(tr("error.busyApplying", "Audio is applying another change; retry in a moment"), true)
    clearInteractionError()
    sceneController.apply(scene)
  }

  Connections {
    target: root.audioService
    function onReadyChanged() {
      if (!root.audioService || !root.audioService.ready) root.cachedAudioSinks = root.cachedAudioSources = []
    }
  }
  AudioRulesController {
    id: rulesStore
    service: root.audioService
    nodes: root.nodes
  }
  PwObjectTracker { objects: [Pipewire.defaultAudioSink, root.rawSource].filter(Boolean) }
  PwNodePeakMonitor {
    id: inputPeakMonitor
    readonly property bool active: (root.opened || root.recordingApplicationCount > 0) && root.inputPeakSupported && !!root.source
    node: active ? root.source : null
    enabled: active
  }
  AudioSceneController {
    id: sceneController
    service: root.audioService
    onFinished: (msg, isErr) => root.showSceneFeedback(msg, isErr)
  }
  Timer {
    id: interactionErrorTimer
    interval: 6000
    onTriggered: root.interactionError = ""
  }
  Timer {
    id: sceneFeedbackTimer
    interval: 6000
    onTriggered: root.sceneFeedback = ""
  }
  Timer {
    id: audioModelRefreshTimer
    interval: 75
    onTriggered: root.refreshDisplayAudioModels()
  }
  Timer {
    id: inputPeakHoldTimer
    interval: 1200
    onTriggered: root.inputPeakHold = 0
  }
  Timer {
    id: inputClippingTimer
    interval: 2500
    onTriggered: root.inputClipping = false
  }

  component BadgeEase: NumberAnimation {
    duration: Style.duration(140)
    easing.type: Easing.OutCubic
  }
  BarIconButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    tooltipText: root.recordingTooltip
    iconComponent: Component {
      Item {
        OpticalGlyph {
          anchors.fill: parent
          text: root.outputIcon()
          fontFamily: root.bar ? root.bar.fontFamily : Style.font.family
          fontSize: Style.bar.iconFont
          color: root.barForeground
        }
        BorderSurface {
          readonly property real bh: Math.max(Style.space(8), Math.round(Style.bar.iconFont * 0.58))
          visible: root.recordingApplicationCount > 0
          width: Math.max(bh, badgeText.implicitWidth + Style.space(3))
          height: bh
          radius: 0
          color: root.urgent
          borderSpec: Border.flat(Commons.Color.popups.background, 1)
          anchors.right: parent.right
          anchors.bottom: parent.bottom
          opacity: root.activeRecordingMuted ? 0.68 : 1
          scale: visible ? 1 : 0.95
          Behavior on opacity { BadgeEase {} }
          Behavior on scale { BadgeEase {} }
          PlainText {
            id: badgeText
            bar: root.bar
            anchors.centerIn: parent
            text: root.inputClipping ? "!" : (root.recordingApplicationCount > 9 ? AudioI18n.formatNumber(9) + "+" : AudioI18n.formatNumber(root.recordingApplicationCount))
            color: Commons.Color.background
            font.pixelSize: Math.max(6, Math.round(parent.height * 0.62))
            font.bold: true
            renderType: Text.NativeRendering
          }
        }
      }
    }
    onPressed: b => b === Qt.RightButton ? root.toggleAllMuted() : (b === Qt.MiddleButton ? root.toggleBarInputMute() : root.toggle())
    onWheelMoved: delta => {
      if (!root.hasOutput) return
      let wheel = Util.wheelSteps(root.wheelAccumulator, delta)
      root.wheelAccumulator = wheel.remainder
      if (!wheel.steps) return
      let volume = root.setOutputVolume(root.outputVolume + wheel.steps * 0.05)
      if (root.bar && root.bar.shell)
        root.bar.shell.summon("omarchy.osd", JSON.stringify({ icon: root.outputIcon(volume), value: Math.round(volume * 100) }))
    }
  }

  KeyboardPanel {
    id: panel
    anchorItem: button
    owner: root
    bar: root.bar
    open: root.opened
    onVisibleChanged: if (!visible) root.clearDisplayAudioModels()
    focusTarget: keyCatcher
    contentWidth: panel.fittedContentWidth(Style.space(380))
    contentHeight: panel.fittedContentHeight(panelColumn.implicitHeight, Style.space(560))

    PanelKeyCatcher {
      id: keyCatcher
      anchors.fill: parent
      LayoutMirroring.enabled: AudioI18n.rightToLeft || Qt.application.layoutDirection === Qt.RightToLeft
      LayoutMirroring.childrenInherit: true
      blocked: root.streamOutputMenuOpen
      onMoveRequested: (dx, dy) => {
        if (!root.cursorActive) return root.cursorActive = true
        if (dy !== 0) root.moveCursor(dy)
        else if (dx !== 0 && root.focusSection === "header") root.headerIndex = Math.max(0, Math.min(1, root.headerIndex + dx))
        else if (dx !== 0) root.adjustVolume(dx * 0.05)
      }
      onActivateRequested: if (root.cursorActive) root.activateCursor()
      onCloseRequested: {
        let outOpen = root.outputDevicesExpanded && root.outputDevicesExpandable
        let inOpen = root.inputDevicesExpanded && root.inputDevicesExpandable
        if (!root.compactDevices || (!outOpen && !inOpen)) return root.close()
        root.toggleDeviceList(outOpen && root.focusSection === "output" ? "output"
          : inOpen && root.focusSection === "input" ? "input" : (outOpen ? "output" : "input"))
      }
      onTabRequested: dir => root.switchPanel(dir)
      onTextKey: t => {
        if ((t !== "m" && t !== "M") || !root.cursorActive || root.focusSection === "scenes") return
        if ((root.focusSection === "streams" || root.focusSection === "recording") && root.selectedIndex >= 0) {
          let list = root.focusSection === "recording" ? root.displayRecordingStreams : root.displayAudioStreams
          if (root.selectedIndex < list.length && !root.directDeviceMutationBusy) root.toggleAudioNodeMute(list[root.selectedIndex])
        } else if (root.focusSection === "input") root.toggleInputMute()
        else root.toggleOutputMute()
      }

      ScrollView {
        id: scrollArea
        anchors.fill: parent
        clip: true
        ScrollBar.horizontal.policy: ScrollBar.AlwaysOff
        ScrollBar.vertical: AudioScrollBar {
          needed: panelColumn.implicitHeight > scrollArea.height
          foreground: root.bar.foreground
        }
        Binding {
          target: scrollArea.contentItem
          property: "interactive"
          value: panelColumn.implicitHeight > scrollArea.height
        }

        Column {
          id: panelColumn
          width: scrollArea.availableWidth
          spacing: Style.space(14)

          PanelHero {
            title: AudioI18n.t("audio.title", "Audio")
            meta: root.outputVolumeName(
              outputSection.sliderDragging ? outputSection.sliderLiveValue : root.outputVolume, root.outputMuted)
            foreground: root.bar.foreground
            fontFamily: root.bar.fontFamily
            iconOpacity: root.outputMuted ? 0.5 : 1.0
            iconComponent: Component {
              PlainText {
                bar: root.bar
                text: root.outputIcon()
                font.pixelSize: Style.font.display
              }
            }
            trailingControl: Component {
              RowLayout {
                spacing: Style.space(8)
                Button {
                  iconText: "󰒓"
                  tooltipText: AudioI18n.t("panel.advancedAudioTooltip", "Advanced audio")
                  foreground: root.bar.foreground
                  fontFamily: root.bar.fontFamily
                  iconSize: Style.font.subtitle * 1.5
                  horizontalPadding: Style.space(5)
                  verticalPadding: Style.space(2)
                  hasCursor: root.cursorActive && root.focusSection === "header" && root.headerIndex === 0
                  onHovered: on => { if (on) root.claimCursor("header", -1, 0) }
                  onClicked: root.openAdvancedAudio()
                }
                ToggleSwitch {
                  id: powerSwitch
                  checked: root.anyAudible
                  hasCursor: root.cursorActive && root.focusSection === "header" && root.headerIndex === 1
                  foreground: root.bar.foreground
                  onHovered: on => { if (on) root.claimCursor("header", -1, 1) }
                  onToggled: root.toggleAllMuted()
                  PanelToolTip {
                    visible: powerSwitch.containsMouse
                    text: root.anyAudible ? AudioI18n.t("audio.mute", "Mute") : AudioI18n.t("audio.unmute", "Unmute")
                    fontFamily: root.bar.fontFamily
                  }
                }
              }
            }
          }

          Column {
            width: parent.width
            spacing: Style.space(6)
            visible: root.audioScenes.length > 0
            PanelSectionHeader {
              text: AudioI18n.t("panel.section.scenes", "SCENES")
              foreground: root.bar.foreground
              fontFamily: root.bar.fontFamily
            }
            Flow {
              id: sceneChipFlow
              width: parent.width
              spacing: Style.space(4)
              Repeater {
                model: root.audioScenes
                delegate: Button {
                  id: sceneChip
                  required property var modelData
                  required property int index
                  width: Math.min(implicitWidth, sceneChipFlow.width)
                  bordered: true
                  text: modelData ? String(modelData.name || "") : ""
                  fontSize: Style.font.caption
                  horizontalPadding: Style.space(8)
                  verticalPadding: Style.space(5)
                  foreground: root.bar.foreground
                  fontFamily: root.bar.fontFamily
                  hasCursor: root.cursorActive && root.focusSection === "scenes" && root.selectedIndex === index
                  onHasCursorChanged: if (hasCursor) root.ensureCursorVisible(sceneChip)
                  onHovered: on => { if (on) root.claimCursor("scenes", sceneChip.index) }
                  onClicked: root.applySceneAt(sceneChip.index)
                }
              }
            }
            AudioNote {
              text: root.sceneFeedback
              bar: root.bar
              font.pixelSize: Style.font.caption
              urgent: root.sceneFeedbackIsError
            }
          }

          AudioPanelSection {
            id: outputSection
            panel: root
            mode: "output"
            nodes: root.displayAudioSinks
          }
          AudioPanelSection {
            id: inputSection
            panel: root
            mode: "input"
            nodes: root.displayAudioSources
          }
          AudioPanelSection {
            id: playbackStreamSection
            panel: root
            mode: "streams"
            nodes: root.displayAudioStreams
          }
          AudioPanelSection {
            id: recordingStreamSection
            panel: root
            mode: "recording"
            nodes: root.displayRecordingStreams
          }
          AudioNote {
            text: root.panelError
            urgent: true
            bar: root.bar
          }
        }
      }
    }
  }
}
