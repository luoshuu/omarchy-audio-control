import QtQuick
import Quickshell.Services.Pipewire
import "../core"
import "../core/Model.js" as Model

Item {
  id: root
  property var service: null
  property var inputDevice: null
  required property bool inputDeviceLive
  property bool sessionActive: false
  readonly property string owner: "microphone-" + Date.now() + "-" + Math.random()
  property bool pending: false
  property bool cancelPending: false
  property bool pendingRecord: false
  property string localError: ""
  property int secondsRemaining: 0
  property bool destroying: false
  readonly property var job: service && service.ready && service.snapshot.microphone
    && service.snapshot.microphone.owner === owner ? service.snapshot.microphone : ({})
  readonly property string rawTestState: String(job.state || "idle")
  readonly property string testState: cancelPending && (pending || rawTestState === "starting")
    ? "cancelling" : rawTestState
  readonly property string error: localError || String(job.error || "")
  readonly property bool microphoneMuted: isMicrophoneMuted()
  readonly property bool busy: pending || testState === "starting" || testState === "cancelling"
    || testState === "recording" || testState === "playing"
  readonly property bool running: ["starting", "recording", "stopping", "playing", "cancelling"].includes(testState)
  readonly property bool readyClip: testState === "ready"
  readonly property real level: microphoneMuted ? 0 : Math.max(0, Math.min(1, Number(peakMonitor.peak) || 0))
  readonly property bool peakMonitorActive: sessionActive && testState === "recording"
    && inputDeviceLive && Model.inputPeakSupported(inputDevice)
  readonly property string description: error !== "" ? error
    : testState === "recording" ? AudioI18n.tnf("micTest.recordingRemaining", Math.max(0, secondsRemaining), AudioI18n.formatNumber(Math.max(0, secondsRemaining)))
    : ({
      starting: AudioI18n.t("micTest.starting", "Starting the microphone test…"),
      stopping: AudioI18n.t("micTest.stopping", "Finishing the partial recording…"),
      cancelling: AudioI18n.t("micTest.cancelling", "Cleaning up the microphone test…"),
      ready: AudioI18n.t("micTest.ready", "Private test clip ready. Play it back or discard it."),
      playing: AudioI18n.t("micTest.playing", "Playing the private test clip through the current output.")
    }[testState] || (microphoneMuted
      ? AudioI18n.t("micTest.unmutePrompt", "Unmute the microphone before recording a test.")
      : AudioI18n.t("micTest.idlePrompt", "Record five seconds from the current input, then choose when to play it back.")))
  readonly property string icon: running ? "󰓛" : (readyClip ? "󰐊" : "󰑊")
  readonly property string actionTooltip: testState === "stopping" || testState === "cancelling"
    ? AudioI18n.t("micTest.tooltip.finishing", "Finishing microphone test")
    : testState === "starting" ? AudioI18n.t("micTest.tooltip.cancel", "Cancel microphone test")
    : running ? AudioI18n.t("micTest.tooltip.stopKeep", "Stop and keep microphone test")
    : readyClip ? AudioI18n.t("micTest.tooltip.play", "Play microphone test")
    : AudioI18n.t("micTest.tooltip.record", "Record five-second microphone test")
  readonly property bool canAct: testState !== "stopping" && testState !== "cancelling"
    && (running || readyClip || !microphoneMuted)

  readonly property bool activeInput: inputDeviceLive && sessionActive
  onRawTestStateChanged: if (!pending && (rawTestState === "idle" || rawTestState === "ready")) cancelPending = false
  onInputDeviceChanged: if (rawTestState !== "idle" || pending) discard()
  onActiveInputChanged: if (!activeInput && (rawTestState !== "idle" || pending)) discard()
  Component.onDestruction: {
    destroying = true
    if (rawTestState !== "idle" || pending) discard()
  }

  function isMicrophoneMuted() {
    return !inputDeviceLive || Model.readNodeMuted(inputDevice, true, service && service.ready ? service.outputs : null)
  }
  function start(record) {
    if (!service || !service.ready || pending || (record && (microphoneMuted || !sessionActive))) return
    let identity = record ? service.identityForNode(inputDevice) : null
    if (record && !identity) return
    pending = true
    pendingRecord = !!record
    cancelPending = false
    localError = ""
    secondsRemaining = record ? 5 : 0
    service.request("microphone.start", { owner, record, identity }, (_r, err) => {
      if (root.destroying) return
      let wasCancelled = root.cancelPending
      root.pending = false
      root.cancelPending = false
      root.localError = err && !(wasCancelled && err.code === "cancelled") ? err.message : ""
    })
  }
  function stop(discardClip) {
    if (!service || !service.ready || (rawTestState === "idle" && !pending)) return
    if (pending || rawTestState === "starting") cancelPending = true
    service.request("microphone.stop", { owner, discard: discardClip }, (_r, err) => {
      if (root.destroying) return
      if (err) root.cancelPending = false
      root.localError = err ? err.message : ""
    })
  }
  function discard() { stop(true) }
  function activate() {
    if (testState === "cancelling") return
    if (rawTestState === "starting" || pending) {
      if (!cancelPending) stop(pending ? pendingRecord : true)
      return
    }
    if (rawTestState === "recording" || rawTestState === "playing") stop(false)
    else start(rawTestState !== "ready")
  }

  PwNodePeakMonitor {
    id: peakMonitor
    node: root.peakMonitorActive ? root.inputDevice : null
    enabled: root.peakMonitorActive
  }
  Timer {
    interval: 1000
    repeat: true
    running: root.testState === "recording"
    onTriggered: root.secondsRemaining = Math.max(0, root.secondsRemaining - 1)
  }
}
