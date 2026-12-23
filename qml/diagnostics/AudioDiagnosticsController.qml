import QtQuick
import Quickshell.Io
import "../core"
import "../core/Model.js" as Model

Item {
  id: root
  required property string speakerTestPath
  required property string recoveryPath
  property var service: null
  property bool sessionActive: false
  property bool mutationBlocked: false
  property var snapshot: Model.emptyAudioDiagnostics()
  property bool loaded: false
  property string error: ""
  property string status: ""
  property bool statusIsError: false
  property bool snapshotValid: false
  property bool speakerCancelled: false
  property bool speakerStopping: false
  property bool recoveryPending: false
  property bool refreshPending: false
  property bool copying: false
  property bool destroying: false
  property string snapshotRevision: ""
  readonly property bool serviceReady: !!service && service.ready
  readonly property var serviceDiagnostics: serviceReady && service && service.snapshot && service.snapshot.diagnostics ? service.snapshot.diagnostics : ({})
  readonly property bool refreshing: refreshPending || serviceDiagnostics.refreshing === true
  readonly property bool speakerTesting: speakerProc.running || speakerStopping
  readonly property bool recovering: recoveryProc.running || recoveryPending
  readonly property bool busy: refreshing || copying || recovering

  onSessionActiveChanged: if (!sessionActive) stopSpeakerTest(false)
  onMutationBlockedChanged: if (mutationBlocked) {
    recoveryPending = false
    stopSpeakerTest(false)
  }
  onServiceDiagnosticsChanged: syncSnapshot()
  Component.onCompleted: syncSnapshot()
  Component.onDestruction: {
    destroying = true
    recoveryPending = speakerProc.running = recoveryProc.running = false
    recoveryRefresh.stop()
    statusTimer.stop()
  }

  function syncSnapshot() {
    let rev = String(serviceDiagnostics.revision || "")
    if (!rev || rev === snapshotRevision) return
    snapshotRevision = rev
    if (serviceDiagnostics.error) {
      loaded = true
      error = String(serviceDiagnostics.error)
    } else if (serviceDiagnostics.snapshot) {
      let res = Model.normalizeAudioDiagnostics(serviceDiagnostics.snapshot)
      snapshotValid = res.valid
      if (res.valid) {
        snapshot = res.value
        loaded = true
      }
      error = res.valid ? "" : AudioI18n.t("diag.collectFailed", "Could not collect audio diagnostics")
    }
  }
  function showStatus(message, isError) {
    status = String(message || "")
    statusIsError = isError === true
    if (status) statusTimer.restart()
  }
  function procStatus(code, okKey, okFallback, failKey, failFallback) {
    showStatus(code === 0 ? AudioI18n.t(okKey, okFallback) : AudioI18n.t(failKey, failFallback), code !== 0)
  }
  function refresh() {
    if (busy || speakerTesting) return
    if (!serviceReady) {
      loaded = true
      error = AudioI18n.t("diag.serviceNotConnected", "Audio service is not connected")
      return
    }
    error = ""
    refreshPending = true
    service.call(root, "diagnostics.refresh", {}, (_r, err) => {
      root.refreshPending = false
      root.syncSnapshot()
      if (err) {
        root.loaded = true
        root.error = err.message
      }
    }, { mutating: false, timeout: 35000 })
  }
  function copySupportReport() {
    if (busy || speakerTesting || !serviceReady || !snapshot.capabilities.supportReport || !snapshot.capabilities.clipboard) return
    copying = true
    service.call(root, "diagnostics.copy", {}, (_r, err) => {
      root.copying = false
      root.showStatus(err
        ? AudioI18n.t("diag.copyFailed", "Could not copy the support report")
        : AudioI18n.t("diag.copied", "Copied the support report"), !!err)
    }, { mutating: false, timeout: 35000 })
  }
  function toggleSpeakerTest() {
    if (speakerStopping) return
    if (speakerProc.running) return stopSpeakerTest(true)
    let sink = snapshot.defaults ? String(snapshot.defaults.output || "") : ""
    if (mutationBlocked || busy || !snapshot.capabilities.speakerTest || !sink) return
    speakerCancelled = false
    speakerProc.command = ["/bin/bash", speakerTestPath, sink]
    speakerProc.running = true
    showStatus(AudioI18n.t("diag.speakerTesting", "Testing each reported output channel…"), false)
  }
  function stopSpeakerTest(showFeedback) {
    if (speakerStopping || !speakerProc.running) return
    speakerCancelled = speakerStopping = true
    speakerProc.running = false
    if (showFeedback) showStatus(AudioI18n.t("diag.speakerStopped", "Stopped the speaker test"), false)
  }
  function finishSpeakerStop() {
    speakerCancelled = speakerStopping = false
    if (!recoveryPending) return
    recoveryPending = false
    runRecovery()
  }
  function runRecovery() {
    if (mutationBlocked || busy || !snapshot.capabilities.recovery) return
    if (speakerTesting) {
      recoveryPending = true
      return stopSpeakerTest(false)
    }
    recoveryProc.command = ["/bin/bash", recoveryPath]
    recoveryProc.running = true
  }

  Connections {
    target: root.service
    function onReadyChanged() {
      if (root.service.ready) return root.error = ""
      root.snapshotRevision = ""
      root.refreshPending = root.loaded = root.snapshotValid = false
      root.error = AudioI18n.t("diag.serviceNotConnected", "Audio service is not connected")
    }
  }
  Process {
    id: speakerProc
    onRunningChanged: if (!root.destroying && !running && root.speakerStopping) root.finishSpeakerStop()
    onExited: code => {
      if (root.destroying) return
      if (!root.speakerCancelled)
        root.procStatus(code, "diag.speakerTestFinished", "Finished the speaker channel test",
          "diag.speakerTestFailed", "Could not complete the speaker channel test")
      root.finishSpeakerStop()
    }
  }
  Process {
    id: recoveryProc
    onExited: code => {
      if (root.destroying) return
      root.procStatus(code, "diag.recoveryFinished", "Finished Omarchy audio recovery",
        "diag.recoveryFailed", "Could not complete Omarchy audio recovery")
      if (code === 0) recoveryRefresh.restart()
    }
  }
  Timer {
    id: recoveryRefresh
    interval: 4000
    onTriggered: if (root.sessionActive) root.refresh()
  }
  Timer {
    id: statusTimer
    interval: 6000
    onTriggered: root.status = ""
  }
}
