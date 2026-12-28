import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Services.Pipewire
import "."
import "AudioProtocol.js" as Protocol
import "Model.js" as Model
import "ReleasePaths.js" as ReleasePaths

// Shell-owned client; UI surfaces share immutable state and send commands here.
Item {
  id: root
  property var shell: null
  property var manifest: null
  property string omarchyPath: ""
  property var backendCommand: []
  property var backendPreparationCommand: [runtime.scriptsDir + "/audio-service", "--prepare"]
  property bool ready: false
  property var capabilities: []
  property string error: ""
  property var snapshot: ({})
  property var stores: ({})
  property var storeErrors: ({})
  property var policies: ({})
  property var profiles: []
  property var ports: []
  property var outputs: ({})
  property var inputLoopbacks: ({})
  property var recordingRouteLoopbacks: ({})
  property var pcmDevices: []
  property var routes: ({ playback: {}, recording: {}, error: "" })
  property var platformHints: Model.parsePlatformAudio(platformAudioFile.text())
  readonly property bool busy: snapshot.busy === true
  readonly property bool transactionBusy: busy && snapshot.operation !== "node.audio" && snapshot.operation !== "node.level"
  readonly property var settings: stores && stores.settings ? stores.settings : ({})
  readonly property bool settingsLoaded: ready && !!(stores && stores.settings)
  readonly property bool settingsWritable: ready && !(storeErrors && storeErrors.settings)
  readonly property bool outputOverdrive: settings.outputOverdrive === true
  readonly property bool compactDevices: settings.compactDevices === true
  readonly property bool wheelAdjustsSliders: settings.wheelAdjustsSliders === true
  readonly property bool captureNotifications: !stores.settings || stores.settings.captureNotifications !== false
  readonly property var scenes: stores && stores.scenes ? stores.scenes.scenes : []
  readonly property bool scenesLoaded: ready && !!(stores && stores.scenes)
  readonly property var pipewireNodes: Pipewire.nodes ? Pipewire.nodes.values : []
  readonly property var nodeGroups: Model.classifyAudioNodes(pipewireNodes, platformHints, ready ? outputs : null)
  readonly property var activeRecordingLabels: Model.uniqueRecordingStreamLabels(
    Model.microphoneRecordingStreams(Model.readyAudioNodes(nodeGroups.recordingStreams)), AudioI18n)

  property var client: null
  property bool destroying: false
  property bool faulted: false
  property bool customBackendCommand: false
  property int consecutiveFailures: 0
  property string lastLevelError: ""
  property string preparedPathOutput: ""
  property var inFlightNodeChanges: ({})
  property var pendingNodeChanges: ({})
  property int activeTransactions: 0
  property int nodeChangeEpoch: 0
  property int resetEpoch: 0
  property var quickPanels: []
  property string lastCatalogRevision: ""
  property var fieldJsonCache: ({})
  property var _nodeIndexSnapshot: null
  property var _nodeIndex: null
  property bool notificationsAvailable: false
  property bool showingPreparingStatus: false
  property var observedRecordingLabels: []
  property bool recordingObservationReady: false
  signal quickPanelOpened()

  onTransactionBusyChanged: if (!transactionBusy) flushNodeChanges()
  onActiveRecordingLabelsChanged: {
    if (recordingObservationReady) recordingTimer.restart()
    else observedRecordingLabels = Model.listSnapshot(activeRecordingLabels)
  }

  function registerQuickPanel(panel) {
    if (panel && !quickPanels.includes(panel)) quickPanels.push(panel)
  }
  function unregisterQuickPanel(panel) {
    let i = quickPanels.indexOf(panel)
    if (i >= 0) quickPanels.splice(i, 1)
  }
  function toggleQuickPanel() {
    let target = quickPanels.find(p => p && p.opened) || quickPanels.find(p => p && p.activeMonitor) || quickPanels.find(Boolean)
    return !!target && typeof target.toggleQuickMixer === "function" && target.toggleQuickMixer()
  }
  function observeRecordingApplications() {
    let current = Model.listSnapshot(activeRecordingLabels)
    let additions = Model.addedRecordingStreamLabels(observedRecordingLabels, current)
    observedRecordingLabels = current
    if (!captureNotifications || additions.length === 0 || !notificationsAvailable) return
    let maxShown = 5
    let safe = additions.slice(0, maxShown).map(a => Array.from(String(a || "")).slice(0, 120).join("")
      .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;"))
    let i18n = typeof AudioI18n !== "undefined" ? AudioI18n : null
    let body = additions.length === 1
      ? (i18n ? i18n.tf("notification.micAccessSingle", safe[0]) : safe[0] + " is now using the microphone.")
      : additions.length > maxShown
        ? (i18n ? i18n.tnf("notification.micAccessMultipleMore", additions.length,
            i18n.formatNumber(additions.length), safe.join(", "), i18n.formatNumber(additions.length - maxShown))
          : additions.length + " applications started using the microphone: " + safe.join(", ")
            + " and " + (additions.length - maxShown) + " more")
        : (i18n ? i18n.tnf("notification.micAccessMultiple", additions.length,
            i18n.formatNumber(additions.length), safe.join(", "))
          : additions.length + " applications started using the microphone: " + safe.join(", "))
    if (body.length > 1024) {
      let cut = body.slice(0, 1021)
      let amp = cut.lastIndexOf("&")
      if (amp >= 0 && cut.indexOf(";", amp) === -1) cut = cut.slice(0, amp)
      body = cut + "…"
    }
    let appName = i18n ? i18n.t("app.title", "Advanced Audio Control") : "Advanced Audio Control"
    let title = i18n ? i18n.t("notification.micAccessTitle", "Microphone access started") : "Microphone access started"
    Quickshell.execDetached([
      "notify-send", "--app-name", appName, "--icon", "audio-input-microphone-symbolic",
      "--urgency", "normal", "--expire-time", "8000", "--", title, body
    ])
  }
  function isNonLevelMutation(method, settings) {
    return !(settings && settings.mutating === false) && !["hello", "health", "state.subscribe",
      "store.read", "diagnostics.refresh", "diagnostics.copy", "node.audio", "node.level"].includes(method)
  }
  function request(method, params, callback, settings) {
    if (!client) {
      let msg = typeof AudioI18n !== "undefined" ? AudioI18n.t("service.starting", "Audio service is starting") : "Audio service is starting"
      if (callback) callback(null, Protocol.failure("not_ready", msg, false))
      return ""
    }
    let tx = isNonLevelMutation(method, settings)
    let wrapped = callback
    let savedPending = null
    let savedEpoch = nodeChangeEpoch || 0
    let savedResetEpoch = resetEpoch || 0
    let syncDone = false
    let idAssigned = false
    if (tx) {
      savedPending = pendingNodeChanges
      if (client.hasCapacity()) {
        pendingNodeChanges = ({})
        nodeChangeEpoch = savedEpoch + 1
      }
      activeTransactions = (activeTransactions || 0) + 1
      wrapped = (result, failure) => {
        syncDone = true
        root.activeTransactions = Math.max(0, (root.activeTransactions || 0) - 1)
        try { if (callback) callback(result, failure) }
        finally { if (idAssigned) root.flushNodeChanges() }
      }
    }
    let id = client.request(method, params || {}, wrapped, settings)
    idAssigned = true
    if (tx && id === "" && savedPending !== null && (resetEpoch || 0) === savedResetEpoch) {
      pendingNodeChanges = savedPending
      nodeChangeEpoch = savedEpoch
    }
    if (tx && syncDone) flushNodeChanges()
    return id
  }
  function call(owner, method, params, onDone, settings) {
    return request(method, params, (res, err) => {
      if (owner && !owner.destroying && onDone) onDone(res, err)
    }, settings)
  }
  function identityForNode(node) {
    if (!ready || !snapshot.graphReady || !node) return null
    let id = Model.nodeObjectId(node)
    let serial = Model.nodeSerial(node)
    if (!id || !serial) return null
    if (root._nodeIndexSnapshot !== snapshot || !root._nodeIndex) {
      let index = Object.create(null)
      for (let n of (snapshot.nodes || [])) index[n.id + ":" + n.serial] = true
      root._nodeIndex = index
      root._nodeIndexSnapshot = snapshot
    }
    return root._nodeIndex[id + ":" + serial] ? { generation: snapshot.generation, id: Number(id), serial } : null
  }
  function clearNodeChanges() {
    inFlightNodeChanges = ({})
    pendingNodeChanges = ({})
    activeTransactions = 0
    nodeChangeEpoch = (nodeChangeEpoch || 0) + 1
    resetEpoch = (resetEpoch || 0) + 1
  }
  function flushNodeChanges() {
    if (!client || !client.hasCapacity() || transactionBusy || (activeTransactions || 0) > 0) return
    let generation = String(snapshot && snapshot.generation || "")
    for (let key of Object.keys(pendingNodeChanges)) {
      let entry = pendingNodeChanges[key]
      if (!entry || (generation !== "" && entry.identity.generation !== generation)) {
        delete pendingNodeChanges[key]
        continue
      }
      if (Model.hasOwn(inFlightNodeChanges, key)) continue
      if (!client.hasCapacity()) break
      delete pendingNodeChanges[key]
      inFlightNodeChanges[key] = { identity: entry.identity, patch: entry.patch, retryOnBusy: false, epoch: nodeChangeEpoch || 0 }
      request("node.level", Object.assign({ identity: entry.identity }, entry.patch), (_r, failure) => {
        let inflight = root.inFlightNodeChanges[key]
        delete root.inFlightNodeChanges[key]
        if (failure && failure.code === "busy" && inflight && inflight.retryOnBusy
            && inflight.epoch === (root.nodeChangeEpoch || 0) && !Model.hasOwn(root.pendingNodeChanges, key))
          root.pendingNodeChanges[key] = { identity: inflight.identity, patch: inflight.patch }
        if (failure && failure.code !== "busy") root.lastLevelError = root.error = failure.message
        else if (!failure && root.lastLevelError && root.error === root.lastLevelError) root.lastLevelError = root.error = ""
        root.flushNodeChanges()
      })
    }
  }
  function changeNode(node, patch) {
    let identity = identityForNode(node)
    if (!identity || !patch || typeof patch !== "object") return false
    let clean = Object.assign({}, patch)
    let keys = Object.keys(clean)
    if (!keys.length) return false
    let key = identity.generation + ":" + identity.id + ":" + identity.serial
    let inflight = Model.hasOwn(inFlightNodeChanges, key) ? inFlightNodeChanges[key] : null
    if (!Model.hasOwn(pendingNodeChanges, key) && inflight && inflight.epoch === (nodeChangeEpoch || 0)
        && Object.keys(inflight.patch).length === keys.length
        && keys.every(k => Model.hasOwn(inflight.patch, k) && inflight.patch[k] === clean[k])) {
      inflight.retryOnBusy = true
      return true
    }
    let prev = Model.hasOwn(pendingNodeChanges, key) ? pendingNodeChanges[key].patch : null
    pendingNodeChanges[key] = { identity, patch: Object.assign({}, prev || {}, clean) }
    flushNodeChanges()
    return true
  }
  function syncFields(value, defaults) {
    for (let name in defaults) {
      let next = value[name] || defaults[name]
      let s = JSON.stringify(next)
      if (s === fieldJsonCache[name]) continue
      fieldJsonCache[name] = s
      root[name] = next
    }
  }
  function scheduleReconnect() {
    if (destroying) return
    consecutiveFailures = Math.min(20, consecutiveFailures + 1)
    if (!customBackendCommand && backendCommand.length > 0 && consecutiveFailures >= 2) backendCommand = []
    reconnectTimer.interval = consecutiveFailures <= 2 ? 3000
      : (consecutiveFailures <= 4 ? 5000 : Math.min(30000, 5000 * Math.pow(2, consecutiveFailures - 4)))
    reconnectTimer.restart()
  }
  function launchBackend() {
    Qt.callLater(() => { if (!root.destroying) backend.running = true })
  }

  Component.onCompleted: {
    customBackendCommand = backendCommand.length > 0
    client = new Protocol.Client({
      expectedBuildId: ReleasePaths.buildId,
      deadline: v => {
        deadlineTimer.stop()
        if (!v || root.destroying) return
        deadlineTimer.interval = Math.max(1, v - Date.now())
        deadlineTimer.start()
      },
      write: frame => backend.write(frame),
      ready: (value, info) => {
        root.ready = value
        root.capabilities = info ? info.capabilities : []
        if (value) {
          root.faulted = false
          root.consecutiveFailures = 0
          root.lastLevelError = root.error = ""
        } else root.clearNodeChanges()
      },
      capacity: () => root.flushNodeChanges(),
      state: value => {
        root.syncFields(value, { stores: {}, storeErrors: {}, policies: {}, routes: {}, outputs: {} })
        let rev = String(value.catalogRevision || "")
        if (!rev || rev !== root.lastCatalogRevision) {
          root.lastCatalogRevision = rev
          root.syncFields(value, { profiles: [], ports: [], inputLoopbacks: {}, recordingRouteLoopbacks: {}, pcmDevices: [] })
        }
        root.snapshot = value
      },
      fault: msg => {
        root.faulted = true
        root.lastLevelError = ""
        root.error = msg
        if (!root.customBackendCommand && String(msg || "").includes("do not match")) root.backendCommand = []
        Qt.callLater(() => {
          if (root.destroying) return
          backend.running = false
          root.scheduleReconnect()
        })
      },
      callbackError: () => console.warn("Audio command callback failed")
    })
    if (backendCommand.length) launchBackend()
    else {
      root.showingPreparingStatus = true
      root.error = AudioI18n.t("service.preparing", "Preparing audio service…")
      root.preparedPathOutput = ""
      prepareBackend.running = true
    }
  }
  Component.onDestruction: {
    destroying = true
    for (let t of [reconnectTimer, deadlineTimer, recordingTimer]) t.stop()
    backend.running = prepareBackend.running = false
    if (client) client.reset(Protocol.failure("disconnected", "Audio plugin closed", false))
  }

  AudioRuntime { id: runtime }
  // Omarchy's recursive plugin watch skips symlinked development checkouts.
  // Watch the stable manifest, outside the build-specific runtime directory.
  FileView {
    id: releaseManifest
    readonly property string directory: root.manifest && root.manifest.__sourceDir || ""
    path: directory ? directory + "/manifest.json" : ""
    watchChanges: true
    printErrors: false
    onFileChanged: {
      reload()
      updateDelay.attempts = 0
      updateDelay.restart()
    }
  }
  Timer {
    id: updateDelay
    property int attempts: 0
    interval: 1000
    onTriggered: {
      if (root.destroying || !releaseManifest.directory || !root.manifest.entryPoints) return
      if (updateCheck.running || (root.ready && root.busy)) return restart()
      updateCheck.command = ["python3", "-B", releaseManifest.directory + "/packaging/build-release.py",
        "--check-linked-update", releaseManifest.directory, root.manifest.entryPoints.service]
      updateCheck.running = true
    }
  }
  Process {
    id: updateCheck
    onExited: (code, status) => {
      if (root.destroying || updateDelay.running || status !== 0) return
      // Only a complete, changed, linked bundle can request a shell reload.
      if (code === 0 && !(root.ready && root.busy))
        Quickshell.execDetached(["omarchy-shell", "shell", "reloadPlugins"])
      else if ((code === 0 || code === 1) && ++updateDelay.attempts < 10)
        updateDelay.restart()
    }
  }
  FileView {
    id: platformAudioFile
    property bool missing: false
    path: String(Quickshell.env("OMARCHY_PLATFORM_AUDIO_FILE") || "").trim() || "/usr/share/omarchy-platform/audio.json"
    blockLoading: true
    watchChanges: true
    printErrors: false
    onLoaded: {
      missing = false
      root.platformHints = Model.parsePlatformAudio(text())
    }
    onLoadFailed: {
      missing = true
      root.platformHints = Model.parsePlatformAudio("")
    }
    onFileChanged: reload()
  }
  PwObjectTracker { objects: root.nodeGroups.recordingStreams }
  Process {
    running: true
    command: ["/bin/sh", "-c", "command -v notify-send >/dev/null 2>&1"]
    onExited: code => root.notificationsAvailable = code === 0
  }
  Timer {
    id: recordingTimer
    interval: root.recordingObservationReady ? 150 : 1500
    running: !root.recordingObservationReady
    onTriggered: {
      if (root.recordingObservationReady) root.observeRecordingApplications()
      else {
        root.observedRecordingLabels = Model.listSnapshot(root.activeRecordingLabels)
        root.recordingObservationReady = true
      }
    }
  }
  Process {
    id: prepareBackend
    command: root.backendPreparationCommand
    stdout: SplitParser {
      splitMarker: ""
      onRead: chunk => {
        if (root.preparedPathOutput.length < 4096)
          root.preparedPathOutput += String(chunk).slice(0, 4096 - root.preparedPathOutput.length)
      }
    }
    stderr: SplitParser {
      splitMarker: "\n"
      onRead: line => {
        let text = String(line).slice(0, 1024)
        console.warn("Audio preparation:", text)
        if (text.startsWith("Audio backend preparation failed:")) {
          root.showingPreparingStatus = false
          root.error = text
        }
      }
    }
    onExited: code => {
      if (root.destroying) return
      let path = root.preparedPathOutput.trim()
      if (code === 0 && path.startsWith("/") && !path.includes("\n")) {
        root.backendCommand = [path, "--plugin"]
        root.showingPreparingStatus = false
        root.error = ""
        return root.launchBackend()
      }
      if (root.showingPreparingStatus) {
        root.showingPreparingStatus = false
        root.error = AudioI18n.t("service.prepareFailed",
          "Audio service preparation failed; see the plugin README for native build requirements")
      }
      root.scheduleReconnect()
    }
  }
  Process {
    id: backend
    command: root.backendCommand
    stdinEnabled: true
    stdout: SplitParser {
      splitMarker: ""
      onRead: chunk => { if (root.client) root.client.feed(chunk) }
    }
    stderr: SplitParser {
      splitMarker: ""
      onRead: chunk => console.warn("Audio backend:", String(chunk).slice(0, 1024))
    }
    onStarted: {
      root.faulted = false
      if (root.client) root.client.open()
    }
    onExited: {
      if (root.destroying) return
      if (!root.faulted) root.error = AudioI18n.t("service.unavailableBackend",
        "Audio service is unavailable; check that the plugin release includes its backend")
      root.faulted = false
      if (root.client) root.client.reset(Protocol.failure("disconnected", root.error, false))
      root.scheduleReconnect()
    }
    onRunningChanged: if (!running && !root.destroying) root.scheduleReconnect()
  }
  Timer {
    id: deadlineTimer
    onTriggered: if (root.client) root.client.tick()
  }
  Timer {
    interval: 15000
    repeat: true
    running: root.ready
    onTriggered: root.request("health", {}, null, { mutating: false, timeout: 5000 })
  }
  Timer {
    id: reconnectTimer
    interval: 3000
    onTriggered: {
      if (root.destroying) return
      if (root.backendCommand.length) backend.running = true
      else if (!prepareBackend.running) {
        root.preparedPathOutput = ""
        prepareBackend.running = true
      }
    }
  }
}
