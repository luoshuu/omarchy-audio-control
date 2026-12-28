import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import Quickshell
import Quickshell.Io
import Quickshell.Services.Pipewire
import qs.Ui
import qs.Commons
import qs.Commons as Commons
import "../core/Model.js" as Model
import "../components"
import "../core"
import "../devices"
import "../diagnostics"
import "../microphone"
import "../routing"
import "../scenes"

Item {
  id: root
  readonly property var tabSpecs: [
    { value: "devices", label: AudioI18n.t("tabs.devices", "Devices"), icon: "󰓃" },
    { value: "bluetooth", label: AudioI18n.t("tabs.bluetooth", "Bluetooth"), icon: "󰂯" },
    { value: "policy", label: AudioI18n.t("tabs.policy", "Policy"), icon: "󰒃" },
    { value: "scenes", label: AudioI18n.t("tabs.scenes", "Scenes"), icon: "󰌨" },
    { value: "routing", label: AudioI18n.t("tabs.routing", "Routing"), icon: "󰘮" },
    { value: "diagnostics", label: AudioI18n.t("tabs.diagnostics", "Diagnostics"), icon: "󰒓" }
  ]

  property var shell: null
  property var manifest: null
  property var service: null
  property var activeRow: null
  property int activeRowIndex: -1
  property bool closingFromHost: false
  property bool openRequested: false
  property bool quickPanelProxyOpen: false
  property bool windowRuleReady: false
  property bool recoveryConfirmOpen: false
  property bool destroying: false
  property string pendingRuleAppMessage: ""
  property var audioCards: []
  property var audioPorts: []
  property string newRuleApp: ""
  property string newOutputGroupName: ""
  property var newOutputGroupMembers: []
  property string aliasEditingDevice: ""
  property var toast: ({ kind: "", text: "", error: false })
  property bool profileSetPending: false
  property string profileSetError: ""
  property string portSetError: ""
  property bool portSetPending: false
  property string settingsSaveError: ""
  property bool audioControlWritePending: false
  property int activeTab: 0
  property int visitedTabs: 1
  property bool cursorActive: false
  property int routingControl: 0
  property int profileMenuCount: 0
  property bool keyboardScrolling: false
  signal closeAllMenus()

  readonly property alias rulesStore: rulesStore
  readonly property bool serviceReady: !!service && service.ready
  readonly property bool opened: window.visible
  readonly property bool sceneWritePending: sceneController.writing
  readonly property bool sceneStatusIsError: toast.kind === "scene" && toast.error
  readonly property bool profilesLoaded: serviceReady && !!service && !!service.snapshot && service.snapshot.catalogReady === true
  readonly property bool bluetoothAutoSwitch: policy.settings["bluetooth.autoswitch-to-headset-profile"] === true
  readonly property string bluetoothProfilePreference: policy.settings["bluetooth.profile-preference"] || "quality"
  readonly property var audioScenes: service ? service.scenes : []
  readonly property bool outputOverdrive: !!service && service.outputOverdrive
  readonly property bool wheelAdjustsSliders: !!service && service.wheelAdjustsSliders
  readonly property bool canWriteSettings: !!service && service.settingsWritable && !audioControlWritePending
  readonly property var managedDevices: rulesStore.managedDevices
  readonly property var pipewireNodes: service ? service.pipewireNodes : (Pipewire.nodes ? Pipewire.nodes.values : [])
  readonly property var svcOutputs: serviceReady && service ? service.outputs : null
  readonly property var outputDevice: Model.outputVolumeNode(
    pipewireNodes, Model.outputDefaultNode(pipewireNodes, Pipewire.defaultAudioSink, svcOutputs), svcOutputs)
  readonly property var inputDevice: {
    let raw = Pipewire.defaultAudioSource
    return Model.usableInputNode(raw, serviceReady && service ? service.inputLoopbacks : null, svcOutputs) && mutableAudioNode(raw) ? raw : null
  }
  readonly property var outputBal: balanceFor(outputDevice)
  readonly property var inputBal: balanceFor(inputDevice)
  readonly property bool diagActive: diagnostics.speakerTesting || diagnostics.recovering
  readonly property bool coreBusy: sceneController.busy || profileSetPending || portSetPending || microphoneTest.busy
  readonly property bool routingMutation: rulesStore.busy || diagActive
  readonly property bool graphMutationBusy: !serviceReady || !service || service.transactionBusy || coreBusy || policy.busy || pcm.busy
  readonly property bool audioMutationBusy: graphMutationBusy || diagActive
  readonly property bool sceneMutationBusy: audioMutationBusy || sceneWritePending
  readonly property bool policyMutationBlocked: coreBusy || diagActive
  readonly property bool hasPolicyToggles: policy.availableCore.length + policy.availableExperimental.length > 0
  readonly property var _limitDeps: [audioMutationBusy, outputOverdrive, outputDevice]
  readonly property color fg: Commons.Color.foreground
  readonly property color urg: Commons.Color.urgent
  readonly property var diagSnap: diagnostics.snapshot
  readonly property var diagCaps: diagSnap.capabilities
  readonly property var diagDefaultOut: (diagSnap.devices || []).find(d => d.direction === "output" && d.default) || null
  readonly property color diagHealthColor: !diagnostics.snapshotValid || diagSnap.healthy ? fg : urg
  readonly property var diagActions: diagActionItems()

  readonly property string error: {
    if (!serviceReady) return service && service.error ? String(service.error) : AudioI18n.t("service.unavailable", "Audio service is unavailable")
    let svc = String(service.error || "")
    let autoErr = String(service.snapshot && service.snapshot.automationError || "")
    let keys = activeTab === 3 ? ["scenes", "preferences", "settings"]
      : activeTab === 4 ? ["rules", "preferences", "settings"] : ["settings", "preferences", "rules", "scenes"]
    let storeErr = keys.map(k => service.storeErrors && service.storeErrors[k] && service.storeErrors[k].message || "").find(Boolean) || ""
    return ([
      [svc, profileSetError, portSetError, settingsSaveError, storeErr],
      [svc, profileSetError, policy.error, storeErr],
      [svc, settingsSaveError, policy.error, storeErr],
      [svc, storeErr, autoErr], [svc, autoErr, storeErr], [svc, storeErr, autoErr]
    ][activeTab] || []).find(Boolean) || ""
  }

  onActiveTabChanged: visitedTabs |= (1 << activeTab)
  onActiveRowChanged: if (activeRow) activeRowIndex = visibleRows().indexOf(activeRow)
  on_LimitDepsChanged: enforceOutputVolumeLimit()
  onServiceChanged: refreshDeviceCatalog()
  onProfileMenuCountChanged: if (profileMenuCount === 0) Qt.callLater(refreshDeviceCatalog)
  onAliasEditingDeviceChanged: if (!aliasEditingDevice && window.visible) focusCatcher()
  onManagedDevicesChanged: if (aliasEditingDevice && !managedDevices.some(d => d.name === aliasEditingDevice)) aliasEditingDevice = ""
  Component.onDestruction: {
    destroying = true
    windowRuleProc.running = false
    statusTimer.stop()
  }

  function focusCatcher() { Qt.callLater(() => { if (window.visible) keyCatcher.forceActiveFocus() }) }
  function pluginId() { return manifest && typeof manifest.id === "string" && manifest.id ? manifest.id : "ssupt.audio-control" }
  function balanceFor(dev) {
    return mutableAudioNode(dev)
      ? Model.nodeStereoBalance(dev, PwAudioChannel.FrontLeft, PwAudioChannel.FrontRight, root.svcOutputs)
      : ({ available: false, value: 0 })
  }
  function canSetPolicy(key) { return policy.loaded && !policy.busy && !policyMutationBlocked && (!key || Model.hasOwn(policy.settings, key)) }
  function toggleQuickPanel() {
    let hb = shell ? shell.bar : null
    if (hb && hb.isBarWidgetOpen && hb.summonBarWidget && hb.hideBarWidget) {
      let id = pluginId()
      let open = hb.isBarWidgetOpen(id) === true
      if ((open ? hb.hideBarWidget(id) : hb.summonBarWidget(id)) !== true) return false
      quickPanelProxyOpen = !open
      return true
    }
    if (!service || !service.toggleQuickPanel || !service.toggleQuickPanel()) return false
    Qt.callLater(() => { if (!root.openRequested && root.shell && root.shell.hide) root.shell.hide(root.pluginId()) })
    return true
  }
  function open(payloadJson) {
    let req = Model.parseAudioOpenRequest(payloadJson)
    if (!req.advanced && toggleQuickPanel()) return
    activeTab = req.tab
    openRequested = true
    quickPanelProxyOpen = closingFromHost = cursorActive = recoveryConfirmOpen = false
    clearCursor()
    profileSetError = portSetError = settingsSaveError = rulesStore.groupError = rulesStore.error = policy.error = aliasEditingDevice = ""
    toast = ({ kind: "", text: "", error: false })
    microphoneTest.discard()
    if (windowRuleReady) showOnCurrentWorkspace()
    else if (!windowRuleProc.running) windowRuleProc.running = true
  }
  function showOnCurrentWorkspace() {
    if (!openRequested) return
    window.visible = true
    Quickshell.execDetached(["/bin/bash", runtime.scriptsDir + "/place-advanced-window"])
    focusCatcher()
  }
  function resetWindowState() {
    openRequested = recoveryConfirmOpen = false
    profileMenuCount = 0
    closeAllMenus()
    microphoneTest.discard()
  }
  function close() {
    if (quickPanelProxyOpen && shell && shell.bar && shell.bar.hideBarWidget) shell.bar.hideBarWidget(pluginId())
    quickPanelProxyOpen = false
    resetWindowState()
    closingFromHost = true
    window.visible = false
    closingFromHost = false
  }
  function mutableAudioNode(node) { return Model.isMutableAudioNode(pipewireNodes, node, root.svcOutputs) }
  function setOutputGroupMemberVolume(node, value) {
    let req = Number(value)
    if (audioMutationBusy || routingMutation || !mutableAudioNode(node) || !isFinite(req)) return false
    try { return !!service && service.changeNode(node, { volume: Math.max(0, Math.min(outputOverdrive ? 1.5 : 1, req)) }) }
    catch (_e) { return false }
  }
  function enforceOutputVolumeLimit() {
    if (service && service.settingsLoaded && service.settingsWritable && !outputOverdrive && !audioMutationBusy
        && mutableAudioNode(outputDevice) && Model.readNodeVolume(outputDevice) > 1)
      service.changeNode(outputDevice, { volume: 1 })
  }
  function refreshDeviceCatalog() {
    if (profileMenuCount > 0) return
    audioCards = service ? service.profiles : []
    audioPorts = service ? service.ports : []
  }
  function setPolicySetting(key, value) { if (!policyMutationBlocked) policy.setSetting(key, value) }
  function setOutputOverdrive(enabled) { if (!audioMutationBusy) setAudioControlSetting("outputOverdrive", enabled) }
  function setBluetoothAutoSwitch(enabled) { setPolicySetting("bluetooth.autoswitch-to-headset-profile", enabled) }
  function setBluetoothProfilePreference(value) { setPolicySetting("bluetooth.profile-preference", value) }
  function setAudioControlSetting(key, value) {
    if (!canWriteSettings || !serviceReady
        || !["outputOverdrive", "captureNotifications", "compactDevices", "wheelAdjustsSliders"].includes(key)) return
    audioControlWritePending = true
    settingsSaveError = ""
    service.call(root, "settings.set", { key, value }, (_r, err) => {
      root.audioControlWritePending = false
      root.settingsSaveError = err ? err.message : ""
    })
  }
  function setBalance(node, value) {
    if (audioMutationBusy || !(node === outputDevice ? outputBal.available : inputBal.available)) return false
    try { return !!service && service.changeNode(node, { balance: value }) } catch (_e) { return false }
  }
  function visibleRows() {
    let out = []
    let walk = item => {
      if (!item || !item.visible) return
      if (item.isAudioRow) return out.push(item)
      for (let c of (item.children || [])) walk(c)
    }
    walk(content.children[activeTab])
    return out
  }
  function clearCursor() {
    activeRow = null
    activeRowIndex = -1
    routingControl = 0
  }
  function handleActiveRowDestroyed(row) {
    if (activeRow !== row) return
    activeRow = null
    if (destroying || !cursorActive) return
    let tab = activeTab
    let savedIdx = activeRowIndex
    let savedCtrl = routingControl
    Qt.callLater(() => {
      if (destroying || !cursorActive || activeTab !== tab || activeRow) return
      let rows = visibleRows()
      if (!rows.length) return clearCursor()
      activeRow = rows[Math.max(0, Math.min(savedIdx < 0 ? 0 : savedIdx, rows.length - 1))]
      routingControl = Math.max(0, Math.min(savedCtrl, (activeRow.subControlCount || 1) - 1))
    })
  }
  function focusRow(row) {
    if (keyboardScrolling) return
    cursorActive = true
    activeRow = row
    routingControl = 0
  }
  function moveCursor(delta) {
    let rows = visibleRows()
    if (!rows.length) return clearCursor()
    let idx = rows.indexOf(activeRow)
    let count = activeRow ? (activeRow.subControlCount || 1) : 1
    if (idx < 0) {
      activeRow = rows[delta < 0 ? rows.length - 1 : 0]
      routingControl = 0
    } else if (delta > 0 && routingControl + 1 < count) routingControl++
    else if (delta < 0 && routingControl > 0) routingControl--
    else {
      let next = Math.max(0, Math.min(rows.length - 1, idx + delta))
      if (next === idx) return
      activeRow = rows[next]
      routingControl = delta < 0 ? (activeRow.subControlCount || 1) - 1 : 0
    }
    if (activeTab === 4) Qt.callLater(() => {
      let t = root.activeRow && root.activeRow.keyboardTarget ? root.activeRow.keyboardTarget(root.routingControl) : root.activeRow
      root.ensureCursorVisible(t)
    })
  }
  function handleMenuToggled(open) {
    profileMenuCount = Math.max(0, profileMenuCount + (open ? 1 : -1))
    if (!open) focusCatcher()
  }
  function selectTab(index) {
    let next = Math.max(0, Math.min(5, index))
    if (next === activeTab) return
    closeAllMenus()
    aliasEditingDevice = ""
    activeTab = next
    clearCursor()
    Model.scrollToItem(scrollArea, content, 0, 0, true)
  }
  function ensureCursorVisible(item) { if (keyboardScrolling) Model.scrollToItem(scrollArea, item, Style.space(100), Style.space(12), false) }
  function runCatalogRequest(method, params, pendingProp, errProp, timeout) {
    if (!service || audioMutationBusy) return
    root[errProp] = ""
    root[pendingProp] = true
    service.call(root, method, params, (res, err) => {
      root[pendingProp] = false
      root[errProp] = err ? err.message : (res && res.message ? res.message : "")
    }, { timeout })
  }
  function setAudioProfile(card, profile) { if (card && card.identity && profile) runCatalogRequest("profile.set", { identity: card.identity, profile }, "profileSetPending", "profileSetError", 100000) }
  function setAudioPort(port, value) { if (port && port.identity && value) runCatalogRequest("port.set", { identity: port.identity, port: value }, "portSetPending", "portSetError", 15000) }
  function showStatus(kind, text, isError) {
    toast = ({ kind, text, error: !!isError })
    statusTimer.restart()
  }
  function clearToast(kind) { if (toast.kind === kind) toast = ({ kind: "", text: "", error: false }) }
  function runRuleWrite(args) {
    clearToast("routing")
    return rulesStore.write(args)
  }
  function runScene(index, fn) {
    let scene = index < 0 ? true : audioScenes[index]
    if (!scene || sceneMutationBusy) return
    clearToast("scene")
    fn(scene)
  }
  function nextSceneName() { return sceneController.nextName(audioScenes) }
  function saveCurrentScene() { runScene(-1, () => sceneController.saveNew(audioScenes)) }
  function deleteSceneAt(index) { runScene(index, s => sceneController.remove(s)) }
  function finishRecoveryDialog(confirmed) {
    if (confirmed) diagnostics.runRecovery()
    recoveryConfirmOpen = false
    focusCatcher()
  }
  function diagGraphDesc() {
    let g = diagSnap.graph
    if (!g.available) return AudioI18n.t("diag.graph.unavailable", "Graph timing is unavailable")
    let d = [
      g.rate > 0 && AudioI18n.tf("diag.graph.rate", AudioI18n.formatNumber(g.rate)),
      g.quantum > 0 && AudioI18n.tnf("diag.graph.samples", g.quantum, AudioI18n.formatNumber(g.quantum)),
      g.latencyMs > 0 && AudioI18n.tf("diag.graph.latency", AudioI18n.formatNumber(g.latencyMs))
    ].filter(Boolean)
    return d.length
      ? AudioI18n.tf(g.source === "active" ? "diag.graph.activeSummary" : "diag.graph.configuredSummary", d.join(" · "))
      : AudioI18n.t("diag.graph.noTiming", "No graph timing reported")
  }
  function diagGraphLoad() {
    let g = diagSnap.graph
    let loadVal = Math.round(g.loadPercent * 10) / 10
    let load = g.loadPercent >= 0
      ? AudioI18n.tf("diag.graph.peakDspLoad", AudioI18n.formatNumber(loadVal))
      : (g.active ? AudioI18n.t("diag.graph.dspLoadUnavailable", "DSP load unavailable")
        : AudioI18n.t("diag.graph.idle", "Graph currently idle"))
    let errs = AudioI18n.tnf("diag.graph.xrunErrors", g.errors, AudioI18n.formatNumber(g.errors))
    return AudioI18n.tf("diag.graph.loadSummary", load, errs)
  }
  function diagActionItems() {
    let ch = diagDefaultOut ? diagDefaultOut.channels : 0
    let chText = AudioI18n.formatNumber(ch)
    let speakerDesc = diagnostics.speakerTesting
      ? AudioI18n.t("diag.action.speakerTestPlaying", "Channel identification is playing on the default output.")
      : diagCaps.speakerTest
        ? (diagDefaultOut
          ? AudioI18n.tnf("diag.action.speakerTestDescNamed", ch, chText, diagDefaultOut.label)
          : AudioI18n.tnf("diag.action.speakerTestDescDefault", ch, chText))
        : AudioI18n.t("diag.action.speakerTestUnavailable", "No testable default output or speaker-test command is available.")
    return [
      { title: diagnostics.speakerTesting
          ? AudioI18n.t("diag.action.stopSpeakerTest", "Stop speaker test")
          : AudioI18n.t("diag.action.testSpeakerChannels", "Test speaker channels"),
        desc: speakerDesc,
        icon: diagnostics.speakerTesting ? "󰓛" : "󰓃", busy: false, urgent: false,
        ok: diagnostics.speakerTesting || (diagCaps.speakerTest && !diagnostics.mutationBlocked && !diagnostics.busy),
        fn: () => diagnostics.toggleSpeakerTest() },
      { title: AudioI18n.t("diag.action.copyReport", "Copy support report"),
        desc: diagnostics.copying
          ? AudioI18n.t("diag.action.copyReportBusy", "Building the report…")
          : (diagCaps.clipboard
            ? AudioI18n.t("diag.action.copyReportDesc", "Copy a sanitized snapshot suitable for an issue report.")
            : AudioI18n.t("diag.action.copyReportNoClipboard", "A Wayland clipboard command is not available.")),
        icon: "󰆏", busy: diagnostics.copying, urgent: false,
        ok: diagnostics.serviceReady && diagCaps.supportReport && diagCaps.clipboard && !diagnostics.refreshing
          && !diagnostics.speakerTesting && !diagnostics.recovering,
        fn: () => diagnostics.copySupportReport() },
      { title: AudioI18n.t("diag.action.recovery", "Run Omarchy audio recovery"),
        desc: diagCaps.recovery
          ? AudioI18n.t("diag.action.recoveryDesc", "After confirmation, open omarchy-restart-audio in a visible terminal. Audio will be interrupted.")
          : AudioI18n.t("diag.action.recoveryUnavailable", "Omarchy's recovery command or terminal launcher is not available."),
        icon: "󰑓", busy: false, urgent: true, ok: diagCaps.recovery && !diagnostics.mutationBlocked && !diagnostics.busy,
        fn: () => {
          if (root.graphMutationBusy || diagnostics.busy || !root.diagCaps.recovery) return
          recoveryConfirm.selectedIndex = 1
          root.recoveryConfirmOpen = true
        } }
    ]
  }

  component TabPage: Column {
    required property int tab
    visible: root.activeTab === tab
    width: parent ? parent.width : 0
    spacing: Style.space(18)
  }
  component NavAction: AudioActionRow { nav: root }
  component NavDropdown: AudioDropdownRow { nav: root }
  component BalanceEnd: PlainText {
    dim: 1.35
    font.pixelSize: Style.font.caption
    Layout.preferredWidth: Style.space(12)
  }
  component NavSlider: AudioRow {
    id: sr
    property string title: ""
    property string subtitle: ""
    property real value: 0
    property bool balanceMode: false
    signal committed(real value)
    nav: root
    bodySpacing: balanceMode ? Style.space(4) : Style.space(6)
    function activateRow() { if (balanceMode && enabled) committed(0) }
    function adjustRow(dx) {
      if (enabled) committed(Math.max(balanceMode ? -1 : 0, Math.min(1, value + dx * (balanceMode ? 0.1 : 0.05))))
    }
    RowLayout {
      width: parent.width
      spacing: Style.space(12)
      AudioRowLabels {
        Layout.fillWidth: true
        title: sr.title
        subtitle: sr.subtitle
        subtitleWrap: Text.WordWrap
      }
      PlainText {
        text: sr.balanceMode
          ? (Math.abs(sr.value) < 0.05 ? AudioI18n.t("balance.center", "CENTER")
            : AudioI18n.tf(sr.value < 0 ? "balance.left" : "balance.right", AudioI18n.formatNumber(Math.round(Math.abs(sr.value) * 100))))
          : AudioI18n.tf("common.percent", AudioI18n.formatNumber(Math.round((srSlider.dragging ? srSlider.liveValue : sr.value) * 100)))
        dim: 1.4
        font.pixelSize: Style.font.caption
        font.bold: true
      }
    }
    RowLayout {
      LayoutMirroring.enabled: sr.balanceMode ? false : sr.LayoutMirroring.enabled
      LayoutMirroring.childrenInherit: true
      width: parent.width
      spacing: sr.balanceMode ? Style.space(8) : 0
      BalanceEnd {
        visible: sr.balanceMode
        text: "L"
      }
      AudioSlider {
        id: srSlider
        Layout.fillWidth: true
        wheelAdjustsSliders: root.wheelAdjustsSliders
        minimum: sr.balanceMode ? -1 : 0
        tickCount: sr.balanceMode ? 3 : 5
        value: sr.value
        enabled: sr.enabled
        onMoved: v => { if (sr.balanceMode) sr.committed(v) }
        onReleased: v => sr.committed(v)
      }
      BalanceEnd {
        visible: sr.balanceMode
        text: "R"
      }
    }
  }
  component SettingToggle: NavAction {
    required property string settingKey
    toggle: true
    enabled: root.canWriteSettings
    onActivated: root.setAudioControlSetting(settingKey, !checked)
  }
  component ToastNote: AudioNote {
    required property string kind
    property string fallbackError: ""
    readonly property bool hasToast: root.toast.kind === kind && root.toast.text !== ""
    text: hasToast ? root.toast.text : fallbackError
    isError: true
    urgent: hasToast ? root.toast.error : true
  }
  component ProfileSection: Column {
    id: ps
    required property string title
    required property string emptyText
    required property bool bluetooth
    required property bool active
    readonly property var cards: Model.audioCardsByBluetooth(root.audioCards, bluetooth)
    width: parent ? parent.width : 0
    spacing: Style.space(18)
    PanelSeparator {}
    AudioNote {
      visible: ps.cards.length === 0
      text: root.profilesLoaded ? ps.emptyText : AudioI18n.t("devices.loadingProfiles", "Loading device profiles…")
    }
    AudioSection {
      visible: ps.cards.length > 0
      title: ps.title
      bodySpacing: Style.space(12)
      Repeater {
        model: ps.active ? ps.cards : []
        delegate: AudioProfileRow {
          required property var modelData
          nav: root
          card: modelData
          currentProfile: String(modelData.activeProfile || "off")
          options: Model.audioProfileOptions(modelData, AudioI18n)
          menuEnabled: !root.audioMutationBusy
          onProfileSelected: p => root.setAudioProfile(modelData, p)
        }
      }
    }
  }

  AudioRuntime { id: runtime }
  Item {
    id: policy
    readonly property var settings: root.service ? root.service.policies : ({})
    readonly property bool loaded: root.serviceReady && !!root.service && !!root.service.snapshot && root.service.snapshot.graphReady === true
    property string error: ""
    property string pendingKey: ""
    readonly property bool writing: pendingKey !== ""
    readonly property bool busy: writing || (!!root.service && root.service.transactionBusy)
    readonly property var coreDefinitions: [
      { key: "node.features.audio.mono", label: AudioI18n.t("policy.mono.label", "Mono audio"),
        description: AudioI18n.t("policy.mono.desc", "Mix left and right output channels so every sound is audible from either speaker.") },
      { key: "linking.pause-playback", label: AudioI18n.t("policy.pauseOnLoss.label", "Pause on output loss"),
        description: AudioI18n.t("policy.pauseOnLoss.desc", "Pause compatible media players when their active output device disappears.") },
      { key: "device.routes.mute-on-alsa-playback-removed", label: AudioI18n.t("policy.muteWiredDisconnect.label", "Mute after wired disconnect"),
        description: AudioI18n.t("policy.muteWiredDisconnect.desc", "Keep playback muted instead of unexpectedly moving it to another output.") },
      { key: "device.routes.mute-on-bluetooth-playback-removed", label: AudioI18n.t("policy.muteBluetoothDisconnect.label", "Mute after Bluetooth disconnect"),
        description: AudioI18n.t("policy.muteBluetoothDisconnect.desc", "Prevent private audio from jumping to speakers when Bluetooth drops.") }
    ]
    readonly property var volumeDefinitions: [
      { key: "device.routes.default-sink-volume", label: AudioI18n.t("policy.defaultSinkVolume.label", "New output devices"),
        description: AudioI18n.t("policy.defaultSinkVolume.desc", "Starting level before WirePlumber has remembered a volume for the device.") },
      { key: "device.routes.default-source-volume", label: AudioI18n.t("policy.defaultSourceVolume.label", "New input devices"),
        description: AudioI18n.t("policy.defaultSourceVolume.desc", "Starting level before WirePlumber has remembered a volume for the microphone.") },
      { key: "node.stream.default-playback-volume", label: AudioI18n.t("policy.defaultPlaybackVolume.label", "New playback apps"),
        description: AudioI18n.t("policy.defaultPlaybackVolume.desc", "Starting level for applications that have not played audio before.") },
      { key: "node.stream.default-capture-volume", label: AudioI18n.t("policy.defaultCaptureVolume.label", "New recording apps"),
        description: AudioI18n.t("policy.defaultCaptureVolume.desc", "Starting level for applications that have not recorded before.") }
    ]
    readonly property var experimentalDefinitions: [
      { key: "monitor.alsa.autodetect-hdmi-channels", label: AudioI18n.t("policy.hdmiChannels.label", "Detect HDMI channel layout"),
        description: AudioI18n.t("policy.hdmiChannels.desc", "Let WirePlumber infer HDMI channel counts. Experimental; some receivers report them incorrectly.") }
    ]
    readonly property var availableCore: coreDefinitions.filter(d => Model.hasOwn(settings, d.key))
    readonly property var availableVolumes: volumeDefinitions.filter(d => Model.hasOwn(settings, d.key))
    readonly property var availableExperimental: experimentalDefinitions.filter(d => Model.hasOwn(settings, d.key))
    function setSetting(key, value) {
      if (!loaded || busy || !Model.hasOwn(settings, key) || typeof settings[key] !== typeof value) return
      if (typeof value === "number") {
        if (!isFinite(value)) return
        value = Math.max(0, Math.min(1, Math.round(value * 20) / 20))
      }
      if (value === settings[key]) return
      error = ""
      pendingKey = key
      root.service.call(root, "policy.set", { generation: root.service.snapshot.generation, key, value }, (_r, err) => {
        policy.pendingKey = ""
        policy.error = err ? err.message : ""
      })
    }
  }
  AudioPcmController {
    id: pcm
    service: root.service
    active: window.visible && root.activeTab === 0
  }
  AudioRulesController {
    id: rulesStore
    service: root.service
    nodes: root.pipewireNodes
    onWriteFinished: ok => {
      let msg = ok ? root.pendingRuleAppMessage : rulesStore.error
      root.pendingRuleAppMessage = ""
      if (!ok || msg) root.showStatus("routing", msg, !ok)
    }
    onGroupFinished: (action, msg, isErr) => {
      if (!isErr && action === "create") root.newOutputGroupName = ""
      if (!isErr && action === "create") root.newOutputGroupMembers = []
      root.showStatus("group", msg, isErr)
    }
  }
  AudioDiagnosticsController {
    id: diagnostics
    service: root.service
    speakerTestPath: runtime.scriptsDir + "/audio-speaker-test"
    recoveryPath: runtime.scriptsDir + "/audio-recovery"
    sessionActive: window.visible && root.activeTab === 5 && !root.recoveryConfirmOpen
    mutationBlocked: root.graphMutationBusy
  }
  AudioSceneController {
    id: sceneController
    service: root.service
    onFinished: (msg, isErr) => root.showStatus("scene", msg, isErr)
  }
  AudioMicrophoneTestController {
    id: microphoneTest
    service: root.service
    inputDevice: root.inputDevice
    inputDeviceLive: root.mutableAudioNode(root.inputDevice)
    sessionActive: window.visible
  }
  Connections {
    target: root.service
    function onProfilesChanged() { root.refreshDeviceCatalog() }
    function onPortsChanged() { root.refreshDeviceCatalog() }
    function onSettingsLoadedChanged() { if (root.service.settingsLoaded) root.enforceOutputVolumeLimit() }
    function onQuickPanelOpened() {
      root.quickPanelProxyOpen = false
      root.close()
    }
  }
  Process {
    id: windowRuleProc
    command: ["/bin/bash", runtime.scriptsDir + "/prepare-advanced-window"]
    onExited: {
      if (root.destroying) return
      root.windowRuleReady = true
      root.showOnCurrentWorkspace()
    }
  }
  Timer {
    id: statusTimer
    interval: 6000
    onTriggered: root.toast = ({ kind: "", text: "", error: false })
  }
  PwObjectTracker { objects: [root.outputDevice, root.inputDevice].filter(Boolean) }

  FloatingWindow {
    id: window
    // Both Hyprland placement helpers match this native window title.
    title: "Advanced Audio Control"
    visible: false
    color: Commons.Color.background
    implicitWidth: 680
    implicitHeight: 560
    minimumSize: Qt.size(640, 440)
    onVisibleChanged: if (!visible && !root.closingFromHost && root.shell && root.shell.hide) root.shell.hide("ssupt.audio-control")

    FocusScope {
      id: windowScope
      anchors.fill: parent
      focus: true
      LayoutMirroring.enabled: AudioI18n.rightToLeft || Qt.application.layoutDirection === Qt.RightToLeft
      LayoutMirroring.childrenInherit: true
      HoverHandler { onPointChanged: root.keyboardScrolling = false }

      PanelKeyCatcher {
        id: keyCatcher
        anchors.fill: parent
        // Channel balance uses physical left and right even in a mirrored panel.
        LayoutMirroring.enabled: windowScope.LayoutMirroring.enabled
          && (!root.activeRow || root.activeRow.balanceMode !== true)
        LayoutMirroring.childrenInherit: false
        blocked: root.profileMenuCount > 0 || root.aliasEditingDevice !== "" || outputGroupCreateRow.nameFocused
        onMoveRequested: (dx, dy) => {
          if (root.recoveryConfirmOpen) {
            if (dx !== 0) recoveryConfirm.selectedIndex = 1 - recoveryConfirm.selectedIndex
            return
          }
          root.keyboardScrolling = true
          if (dx !== 0) {
            root.cursorActive = true
            if (root.activeRow && root.activeRow.visible) root.activeRow.adjustRow(dx, root.routingControl)
          } else if (!root.cursorActive) {
            root.cursorActive = true
            if (!root.activeRow || !root.activeRow.visible) root.moveCursor(1)
          } else if (dy !== 0) root.moveCursor(dy)
        }
        onTabRequested: dir => {
          if (root.recoveryConfirmOpen) return recoveryConfirm.selectedIndex = 1 - recoveryConfirm.selectedIndex
          root.keyboardScrolling = true
          root.selectTab((root.activeTab + (dir < 0 ? 5 : 1)) % 6)
        }
        onActivateRequested: {
          if (root.recoveryConfirmOpen) root.finishRecoveryDialog(recoveryConfirm.selectedIndex !== 0)
          else if (root.cursorActive && root.activeRow && root.activeRow.visible) {
            root.activeRowIndex = root.visibleRows().indexOf(root.activeRow)
            root.activeRow.activateRow(root.routingControl)
          }
        }
        onCloseRequested: {
          if (root.recoveryConfirmOpen) return root.finishRecoveryDialog(false)
          root.resetWindowState()
          if (root.shell && root.shell.hide) root.shell.hide("ssupt.audio-control")
          else window.visible = false
        }

        Column {
          id: frame
          anchors.fill: parent
          anchors.margins: Style.space(22)
          spacing: Style.space(18)
          Column {
            id: fixedHeader
            width: parent.width
            spacing: Style.space(18)
            PanelHero {
              title: AudioI18n.t("audio.title", "Audio")
              meta: AudioI18n.t("advanced.subtitle", "Configure devices, automation, safety, and live audio diagnostics.")
              iconComponent: Component {
                PlainText {
                  text: ""
                  font.pixelSize: Style.font.display
                }
              }
            }
            PanelSeparator {}
            ButtonGroup {
              options: root.tabSpecs
              value: root.tabSpecs[root.activeTab].value
              focusable: false
              onChanged: val => root.selectTab(Math.max(0, root.tabSpecs.findIndex(t => t.value === val)))
            }
          }
          ScrollView {
            id: scrollArea
            width: parent.width
            height: Math.max(0, frame.height - fixedHeader.height - frame.spacing)
            clip: true
            ScrollBar.horizontal.policy: ScrollBar.AlwaysOff
            ScrollBar.vertical: AudioScrollBar { needed: content.implicitHeight > scrollArea.height }

            Column {
              id: content
              width: scrollArea.availableWidth
              spacing: Style.space(18)

              TabPage {
                tab: 0
                AudioSection {
                  title: AudioI18n.t("devices.section.outputRange", "OUTPUT RANGE")
                  NavAction {
                    toggle: true
                    title: AudioI18n.t("devices.volumeBoost.title", "Allow volume boost")
                    description: AudioI18n.t("devices.volumeBoost.desc", "Extend device and application output volume from 100% to 150%.")
                    checked: root.outputOverdrive
                    enabled: root.canWriteSettings && !root.audioMutationBusy
                    onActivated: root.setOutputOverdrive(!root.outputOverdrive)
                  }
                }
                AudioSection {
                  visible: root.audioPorts.length > 0
                  separator: true
                  title: AudioI18n.t("devices.section.ports", "DEVICE PORTS")
                  bodySpacing: Style.space(12)
                  Repeater {
                    model: (root.visitedTabs & 1) ? root.audioPorts : []
                    delegate: NavDropdown {
                      required property var modelData
                      title: modelData.label
                      subtitle: modelData.direction === "output"
                        ? AudioI18n.t("devices.port.output", "Output port")
                        : AudioI18n.t("devices.port.input", "Input port")
                      value: String(modelData.activePort || "")
                      options: modelData.ports
                      menuEnabled: !root.audioMutationBusy
                      onSelected: v => root.setAudioPort(modelData, v)
                    }
                  }
                }
                ProfileSection {
                  title: AudioI18n.t("devices.section.profiles", "DEVICE PROFILES")
                  emptyText: AudioI18n.t("devices.profilesEmpty", "No configurable audio devices found")
                  bluetooth: false
                  active: (root.visitedTabs & 1) !== 0
                }
                AudioSection {
                  separator: true
                  title: AudioI18n.t("devices.section.mixerControls", "MIXER CONTROLS")
                  Repeater {
                    model: [
                      { key: "compactDevices", title: AudioI18n.t("devices.compactDevices.title", "Compact device lists"),
                        desc: AudioI18n.t("devices.compactDevices.desc", "Show only the current output and microphone in the quick mixer; select one to choose another device.") },
                      { key: "wheelAdjustsSliders", title: AudioI18n.t("devices.wheelSliders.title", "Adjust sliders with the scroll wheel"),
                        desc: AudioI18n.t("devices.wheelSliders.desc", "Turn this off to scroll the mixer when the pointer is over a slider.") }
                    ]
                    delegate: SettingToggle {
                      required property var modelData
                      settingKey: modelData.key
                      title: modelData.title
                      description: modelData.desc
                      checked: modelData.key === "compactDevices" ? (!!root.service && root.service.compactDevices) : root.wheelAdjustsSliders
                    }
                  }
                }
                AudioSection {
                  visible: root.outputBal.available || root.inputBal.available
                  separator: true
                  title: AudioI18n.t("devices.section.balance", "CHANNEL BALANCE")
                  Repeater {
                    model: ["devices.balance.output", "devices.balance.input"]
                    delegate: NavSlider {
                      required property string modelData
                      required property int index
                      readonly property var bal: index === 0 ? root.outputBal : root.inputBal
                      readonly property var dev: index === 0 ? root.outputDevice : root.inputDevice
                      visible: bal.available
                      balanceMode: true
                      title: AudioI18n.tf(modelData, rulesStore.nodeLabel(dev))
                      value: bal.value
                      enabled: !root.audioMutationBusy
                      onCommitted: v => root.setBalance(dev, v)
                    }
                  }
                }
                AudioSection {
                  visible: !!root.inputDevice
                  separator: true
                  title: AudioI18n.t("devices.section.micTest", "MICROPHONE TEST")
                  NavAction {
                    title: AudioI18n.tf("devices.micTest.title", rulesStore.nodeLabel(root.inputDevice))
                    description: microphoneTest.description
                    urgentDescription: microphoneTest.error !== ""
                    icon: microphoneTest.icon
                    actionTooltip: microphoneTest.actionTooltip
                    secondaryIcon: microphoneTest.readyClip && !microphoneTest.running ? "󰆴" : ""
                    secondaryTooltip: AudioI18n.t("devices.micTest.discardTooltip", "Discard microphone test")
                    secondaryUrgent: true
                    enabled: !sceneController.busy && !profileSetPending && !portSetPending && !policy.writing && !root.diagActive
                    actionEnabled: microphoneTest.canAct
                    meterLevel: microphoneTest.level
                    meterDim: microphoneTest.microphoneMuted
                    onActivated: microphoneTest.activate()
                    onSecondaryActivated: microphoneTest.discard()
                  }
                }
                AudioSection {
                  visible: pcm.devices.length > 0
                  separator: true
                  title: AudioI18n.t("devices.section.pcm", "HARDWARE PCM FORMAT")
                  description: AudioI18n.t("devices.pcm.desc", "Select Auto to use WirePlumber’s defaults. Changing a format restarts WirePlumber and may briefly interrupt audio.")
                  Repeater {
                    model: (root.visitedTabs & 1) ? pcm.devices : []
                    delegate: NavDropdown {
                      required property var modelData
                      readonly property var mode: pcm.modeFor(modelData)
                      readonly property bool resetPending: pcm.resetPending(modelData)
                      title: modelData.label
                      subtitle: resetPending ? AudioI18n.t("pcm.autoResetPending", "Auto reset pending")
                        : !modelData.identity ? AudioI18n.t("pcm.disconnected", "Disconnected")
                        : (modelData.direction === "input"
                          ? AudioI18n.t("pcm.inputFormat", "Input PCM format")
                          : AudioI18n.t("pcm.outputFormat", "Output PCM format"))
                      value: pcm.modeKey(mode)
                      options: pcm.options(modelData)
                      resetVisible: mode !== null || resetPending
                      resetLabel: resetPending ? AudioI18n.t("common.retry", "Retry") : AudioI18n.t("common.reset", "Reset")
                      menuEnabled: !root.audioMutationBusy && !pcm.loading
                      onSelected: v => pcm.choose(modelData, v)
                      onResetRequested: pcm.choose(modelData, "auto")
                    }
                  }
                }
                AudioNote {
                  text: pcm.status
                  isError: true
                  urgent: pcm.statusIsError
                }
              }

              TabPage {
                tab: 1
                AudioSection {
                  title: AudioI18n.t("bluetooth.section.policy", "BLUETOOTH POLICY")
                  NavAction {
                    toggle: true
                    title: AudioI18n.t("bluetooth.autoHeadset.title", "Automatic headset mode")
                    description: AudioI18n.t("bluetooth.autoHeadset.desc", "Switch to headset mode when an application records.")
                    checked: root.bluetoothAutoSwitch
                    busy: policy.busy
                    enabled: root.canSetPolicy("bluetooth.autoswitch-to-headset-profile")
                    onActivated: root.setBluetoothAutoSwitch(!root.bluetoothAutoSwitch)
                  }
                  NavDropdown {
                    title: AudioI18n.t("bluetooth.profilePref.title", "Profile preference")
                    subtitle: AudioI18n.t("bluetooth.profilePref.subtitle", "Automatic profile selection")
                    value: root.bluetoothProfilePreference
                    options: [
                      { value: "quality", label: AudioI18n.t("bluetooth.profilePref.quality", "Prefer quality") },
                      { value: "latency", label: AudioI18n.t("bluetooth.profilePref.latency", "Prefer lower latency") }
                    ]
                    menuEnabled: root.canSetPolicy("bluetooth.profile-preference")
                    onSelected: v => root.setBluetoothProfilePreference(v)
                  }
                }
                ProfileSection {
                  title: AudioI18n.t("bluetooth.section.codecs", "BLUETOOTH CODECS")
                  emptyText: AudioI18n.t("bluetooth.empty", "No Bluetooth audio device connected")
                  bluetooth: true
                  active: (root.visitedTabs & 2) !== 0
                }
              }

              TabPage {
                tab: 2
                AudioNote {
                  readonly property bool anyPolicy: root.hasPolicyToggles || policy.availableVolumes.length > 0
                  visible: !policy.loaded || anyPolicy || policy.error === ""
                  text: !policy.loaded ? AudioI18n.t("policy.loading", "Loading audio safety policies…")
                    : !anyPolicy ? AudioI18n.t("policy.unsupported", "This WirePlumber version does not expose the supported policy controls.")
                    : AudioI18n.t("policy.note", "WirePlumber policies apply system-wide and are saved immediately. Unsupported controls are hidden automatically.")
                }
                Repeater {
                  model: [
                    AudioI18n.t("policy.section.safety", "SAFETY & ACCESSIBILITY"),
                    AudioI18n.t("policy.section.experimental", "EXPERIMENTAL")
                  ]
                  delegate: AudioSection {
                    required property string modelData
                    required property int index
                    visible: (index === 0 ? policy.availableCore : policy.availableExperimental).length > 0
                    separator: index === 1 && policy.availableCore.length > 0
                    title: modelData
                    Repeater {
                      model: (root.visitedTabs & 4) ? (index === 0 ? policy.coreDefinitions : policy.experimentalDefinitions) : []
                      delegate: NavAction {
                        required property var modelData
                        visible: Model.hasOwn(policy.settings, modelData.key)
                        toggle: true
                        definition: modelData
                        checked: Model.mapValue(policy.settings, modelData.key, false) === true
                        busy: policy.busy && policy.pendingKey === modelData.key
                        enabled: root.canSetPolicy("")
                        opacity: enabled ? 1 : 0.6
                        onActivated: root.setPolicySetting(modelData.key, !checked)
                      }
                    }
                  }
                }
                AudioSection {
                  separator: root.hasPolicyToggles
                  title: AudioI18n.t("policy.section.micPrivacy", "MICROPHONE PRIVACY")
                  SettingToggle {
                    settingKey: "captureNotifications"
                    title: AudioI18n.t("policy.captureNotifications.title", "Capture-start notifications")
                    description: AudioI18n.t("policy.captureNotifications.desc", "Notify when a new application begins using the microphone. Respects Do Not Disturb and ignores existing captures at shell startup.")
                    checked: !root.service || root.service.captureNotifications
                  }
                }
                AudioSection {
                  visible: policy.availableVolumes.length > 0
                  separator: true
                  title: AudioI18n.t("policy.section.startingVolumes", "STARTING VOLUMES")
                  Repeater {
                    model: (root.visitedTabs & 4) ? policy.volumeDefinitions : []
                    delegate: NavSlider {
                      required property var modelData
                      visible: Model.hasOwn(policy.settings, modelData.key)
                      title: modelData.label
                      subtitle: modelData.description
                      value: Number(Model.mapValue(policy.settings, modelData.key, 0))
                      enabled: root.canSetPolicy("")
                      opacity: enabled ? 1 : 0.6
                      onCommitted: v => root.setPolicySetting(modelData.key, v)
                    }
                  }
                }
              }

              TabPage {
                tab: 3
                spacing: Style.space(8)
                AudioNote { text: AudioI18n.t("scenes.note", "Scenes snapshot defaults, device volume, microphone mute, balance, ports, and card profiles so you can restore the whole setup at once. Applying a scene unmutes captured outputs and restores saved microphone mute states.") }
                NavAction {
                  title: AudioI18n.t("scenes.save.title", "Save current state as a new scene")
                  description: root.sceneMutationBusy ? AudioI18n.t("scenes.updating", "Updating the audio scene…")
                    : AudioI18n.t("scenes.save.desc", "Captures every connected device with its current settings.")
                  icon: "󰆓"
                  actionEnabled: !root.sceneMutationBusy
                  rowClickable: true
                  onActivated: root.saveCurrentScene()
                }
                Repeater {
                  model: (root.visitedTabs & 8) ? root.audioScenes : []
                  delegate: NavAction {
                    required property var modelData
                    required property int index
                    title: String(modelData.name || "")
                    description: !root.sceneMutationBusy
                      ? (Model.sceneSummary(modelData, AudioI18n) || AudioI18n.t("scenes.applyFallback", "Apply this scene to every saved device."))
                      : AudioI18n.t("scenes.finishing", "Finishing the current scene operation…")
                    icon: "󰐊"
                    actionTooltip: AudioI18n.t("scenes.applyTooltip", "Apply scene")
                    secondaryIcon: "󰆴"
                    secondaryTooltip: AudioI18n.t("scenes.deleteTooltip", "Delete scene")
                    secondaryUrgent: true
                    actionEnabled: !root.sceneMutationBusy
                    rowClickable: true
                    onActivated: root.runScene(index, s => sceneController.apply(s))
                    onSecondaryActivated: root.deleteSceneAt(index)
                  }
                }
                AudioNote {
                  visible: !!root.service && root.service.scenesLoaded && root.audioScenes.length === 0
                  text: AudioI18n.t("scenes.empty", "No scenes saved yet. Capture the current setup to restore it later from here or from the quick mixer.")
                }
                ToastNote { kind: "scene" }
              }

              TabPage {
                tab: 4
                AudioSection {
                  title: AudioI18n.t("routing.section.outputGroups", "OUTPUT GROUPS")
                  description: AudioI18n.t("routing.outputGroups.desc", "Play through two or more connected outputs at once. Groups appear as one destination everywhere else in the mixer. Devices with separate clocks—especially Bluetooth—may drift slightly.")
                  AudioOutputGroupCreateRow {
                    id: outputGroupCreateRow
                    nav: root
                    groupName: root.newOutputGroupName
                    selectedMembers: root.newOutputGroupMembers
                    options: rulesStore.outputGroupMemberOptions
                    busy: root.routingMutation
                    onNameEdited: v => root.newOutputGroupName = v
                    onMembersEdited: v => root.newOutputGroupMembers = v
                    onCreateRequested: {
                      root.clearToast("group")
                      rulesStore.mutateGroup("create", { name: root.newOutputGroupName, members: root.newOutputGroupMembers }, root.routingMutation)
                    }
                    onFocusExited: root.focusCatcher()
                  }
                  Repeater {
                    model: (root.visitedTabs & 16) ? rulesStore.outputGroups : []
                    delegate: AudioOutputGroupRow {
                      required property var modelData
                      nav: root
                      rulesStore: root.rulesStore
                      group: modelData
                    }
                  }
                  ToastNote {
                    kind: "group"
                    fallbackError: rulesStore.groupError
                  }
                }
                AudioSection {
                  title: AudioI18n.t("routing.section.appRouting", "APPLICATION ROUTING")
                  description: AudioI18n.t("routing.appRouting.desc", "Pin an application to a device and it is routed there every time it starts, whenever the device is present. Rules keep working while the application or device is offline.")
                  NavDropdown {
                    title: AudioI18n.t("routing.pinApp.title", "Pin application")
                    subtitle: root.newRuleApp || AudioI18n.t("routing.pinApp.subtitle", "Pick a running application")
                    triggerLabel: AudioI18n.t("routing.pinApp.trigger", "Choose an application")
                    value: root.newRuleApp
                    options: rulesStore.availableApplicationLabels.map(a => ({ value: a, label: a }))
                    menuEnabled: rulesStore.availableApplicationLabels.length > 0
                    onSelected: v => root.newRuleApp = v
                  }
                  NavDropdown {
                    title: AudioI18n.t("routing.routeTo.title", "Route it to")
                    subtitle: AudioI18n.t("routing.routeTo.subtitle", "Outputs pin playback, inputs pin recording.")
                    triggerLabel: AudioI18n.t("routing.routeTo.trigger", "Choose a device")
                    value: ""
                    options: rulesStore.targetOptions
                    menuEnabled: root.newRuleApp !== "" && !root.routingMutation
                    onSelected: v => {
                      let dir = v ? rulesStore.directionForTarget(v) : ""
                      if (!dir) return
                      root.pendingRuleAppMessage = AudioI18n.tf("routing.pinnedToast", root.newRuleApp)
                      if (root.runRuleWrite(["set-app", root.newRuleApp, dir, v])) root.newRuleApp = ""
                      else root.pendingRuleAppMessage = ""
                    }
                  }
                  Repeater {
                    model: (root.visitedTabs & 16) ? rulesStore.rules.appRules : []
                    delegate: NavDropdown {
                      required property var modelData
                      readonly property string target: String(modelData.target || "")
                      title: String(modelData.app || "")
                      subtitle: rulesStore.ruleSubtitle(modelData)
                      subtitleColor: rulesStore.targetIsLive(target) ? Qt.darker(root.fg, 1.35) : root.urg
                      value: target
                      options: rulesStore.optionsFor(String(modelData.direction || "playback"), target)
                      menuEnabled: !root.routingMutation
                      actionIcon: "󰆴"
                      actionTooltip: AudioI18n.t("routing.deleteRuleTooltip", "Delete rule")
                      actionUrgent: true
                      keyboardControl: root.routingControl
                      onSelected: v => root.runRuleWrite(v ? ["set-app", modelData.app, modelData.direction, v]
                        : ["del-app", modelData.app, modelData.direction])
                      onActionTriggered: root.runRuleWrite(["del-app", modelData.app, modelData.direction])
                    }
                  }
                }
                AudioSection {
                  title: AudioI18n.t("routing.section.manageDevices", "MANAGE DEVICES")
                  description: AudioI18n.t("routing.manageDevices.desc", "Give a device a custom name, favorite it to sort it first, or hide it from mixer device lists.")
                  Repeater {
                    model: (root.visitedTabs & 16) ? root.managedDevices : []
                    delegate: AudioDevicePrefRow {
                      required property var modelData
                      nav: root
                      deviceName: String(modelData.name || "")
                      title: String(modelData.title || "")
                      favorite: modelData.favorite === true
                      hidden: modelData.hidden === true
                      editingAlias: !!deviceName && root.aliasEditingDevice === deviceName
                      aliasValue: rulesStore.aliasFor(deviceName) || title
                      busy: root.routingMutation
                      keyboardControl: root.routingControl
                      onAliasEditStarted: root.aliasEditingDevice = deviceName
                      onAliasCommitted: text => root.runRuleWrite(["set-alias", deviceName, String(text || "").trim()])
                        ? (root.aliasEditingDevice = "") : root.showStatus("routing", AudioI18n.t("routing.busyChange", "Another routing change is still finishing"), true)
                      onAliasCancelled: root.aliasEditingDevice = ""
                      onFavoriteToggled: root.runRuleWrite(["set-flag", deviceName, "favorite", String(!favorite)])
                      onHiddenToggled: root.runRuleWrite(["set-flag", deviceName, "hidden", String(!hidden)])
                    }
                  }
                  ToastNote {
                    kind: "routing"
                    fallbackError: rulesStore.error
                  }
                }
              }

              TabPage {
                tab: 5
                AudioNote { text: AudioI18n.t("diag.note", "Inspect the live audio graph without changing it. Support reports omit logs, account details, configuration files, and internal device identifiers.") }
                AudioSection {
                  title: AudioI18n.t("diag.section.health", "SYSTEM HEALTH")
                  NavAction {
                    title: diagnostics.snapshotValid ? AudioI18n.t("diag.checkAgain", "Check system health again") : AudioI18n.t("diag.check", "Check system health")
                    description: diagnostics.refreshing ? AudioI18n.t("diag.collecting", "Collecting a new read-only snapshot…")
                      : AudioI18n.t("diag.checkDesc", "Inspect services, graph statistics, devices, formats, and routes.")
                    icon: "󰑐"
                    busy: diagnostics.refreshing
                    actionEnabled: !diagnostics.copying && !diagnostics.speakerTesting && !diagnostics.recovering
                    onActivated: diagnostics.refresh()
                  }
                  AudioNote {
                    text: diagnostics.error
                    urgent: true
                  }
                  AudioRow {
                    hoverEnabled: false
                    bodySpacing: Style.space(8)
                    RowLayout {
                      width: parent.width
                      spacing: Style.space(8)
                      PlainText {
                        text: diagnostics.refreshing ? "󰔟" : (!diagnostics.snapshotValid ? "󰋗" : (root.diagSnap.healthy ? "󰄬" : "󰀦"))
                        color: root.diagHealthColor
                        font.pixelSize: Style.font.iconLarge
                      }
                      AudioRowLabels {
                        Layout.fillWidth: true
                        title: diagnostics.refreshing ? AudioI18n.t("diag.checkingServices", "Checking audio services…")
                          : !diagnostics.snapshotValid ? AudioI18n.t("diag.notRun", "Health check has not run")
                          : root.diagSnap.healthy ? AudioI18n.t("diag.healthy", "Audio system is healthy") : AudioI18n.t("diag.needsAttention", "Audio needs attention")
                        titleColor: root.diagHealthColor
                        subtitle: diagnostics.snapshotValid
                          ? AudioI18n.tf("diag.versions",
                              root.diagSnap.versions.pipewire || AudioI18n.t("diag.unknownVersion", "unknown"),
                              root.diagSnap.versions.wireplumber || AudioI18n.t("diag.unknownVersion", "unknown"))
                          : AudioI18n.t("diag.useButtonAbove", "Use the button above to collect diagnostics.")
                      }
                    }
                    Repeater {
                      model: diagnostics.snapshotValid ? root.diagSnap.services : []
                      delegate: RowLayout {
                        required property var modelData
                        width: parent.width
                        spacing: Style.space(7)
                        Rectangle {
                          Layout.preferredWidth: Style.space(6)
                          Layout.preferredHeight: Style.space(6)
                          color: modelData.active ? root.fg : root.urg
                        }
                        PlainText {
                          Layout.fillWidth: true
                          text: modelData.label
                          font.pixelSize: Style.font.caption
                          elide: Text.ElideRight
                        }
                        PlainText {
                          text: modelData.active ? AudioI18n.t("diag.serviceRunning", "running") : modelData.activeState + "/" + modelData.subState
                          color: modelData.active ? Qt.darker(root.fg, 1.35) : root.urg
                          font.pixelSize: Style.font.caption
                        }
                      }
                    }
                  }
                }
                AudioSection {
                  visible: diagnostics.snapshotValid
                  title: AudioI18n.t("diag.section.graph", "PIPEWIRE GRAPH")
                  AudioRow {
                    hoverEnabled: false
                    bodySpacing: Style.space(4)
                    AudioRowLabels {
                      width: parent.width
                      title: root.diagGraphDesc()
                      subtitle: root.diagGraphLoad()
                      subtitleColor: root.diagSnap.graph.errors > 0 ? root.urg : Qt.darker(root.fg, 1.35)
                      subtitleWrap: Text.WordWrap
                    }
                  }
                  Repeater {
                    model: root.diagSnap.warnings
                    delegate: AudioNote {
                      required property string modelData
                      text: "󰀦  " + modelData
                      urgent: true
                      font.pixelSize: Style.font.caption
                    }
                  }
                }
                AudioSection {
                  visible: diagnostics.snapshotValid
                  title: AudioI18n.t("diag.section.deviceFormats", "NEGOTIATED DEVICE FORMATS")
                  Repeater {
                    model: root.diagSnap.devices
                    delegate: AudioRow {
                      required property var modelData
                      hoverEnabled: false
                      bodySpacing: Style.space(3)
                      AudioRowLabels {
                        width: parent.width
                        title: (modelData.direction === "output" ? "󰓃  " : "󰍬  ")
                          + (modelData.default ? AudioI18n.tf("diag.deviceDefault", modelData.label) : modelData.label)
                        boldTitle: modelData.default
                        subtitle: [modelData.format, modelData.channelMap, modelData.profile,
                          modelData.codec ? AudioI18n.tf("diag.deviceCodec", modelData.codec) : "",
                          modelData.port, modelData.state || AudioI18n.t("diag.unknownState", "unknown")].filter(Boolean).join(" · ")
                        subtitleWrap: Text.WordWrap
                      }
                    }
                  }
                  AudioNote {
                    visible: diagnostics.loaded && root.diagSnap.devices.length === 0
                    text: AudioI18n.t("diag.noDevices", "No playback or recording device is currently available.")
                  }
                }
                AudioSection {
                  visible: diagnostics.snapshotValid
                  title: AudioI18n.t("diag.section.activeRoutes", "ACTIVE ROUTES")
                  Repeater {
                    model: root.diagSnap.routes
                    delegate: AudioNote {
                      required property var modelData
                      dim: 1
                      text: (modelData.direction === "recording" ? "󰍬  " : "󰐊  ")
                        + modelData.labels.join(LayoutMirroring.enabled ? "  ←  " : "  →  ")
                    }
                  }
                  AudioNote {
                    visible: diagnostics.loaded && root.diagSnap.routes.length === 0
                    text: root.diagCaps.topology
                      ? AudioI18n.t("diag.noRoutes", "No application audio route is active.")
                      : AudioI18n.t("diag.topologyUnavailable", "Active route topology is unavailable.")
                  }
                }
                AudioSection {
                  title: AudioI18n.t("diag.section.actions", "DIAGNOSTIC ACTIONS")
                  Repeater {
                    model: 3
                    delegate: NavAction {
                      required property int index
                      readonly property var item: root.diagActions[index]
                      title: item.title
                      description: item.desc
                      icon: item.icon
                      busy: item.busy
                      urgentAction: item.urgent
                      actionEnabled: item.ok
                      onActivated: item.fn()
                    }
                  }
                  AudioNote {
                    text: diagnostics.status
                    isError: true
                    urgent: diagnostics.statusIsError
                  }
                }
              }

              AudioNote {
                text: root.error
                urgent: true
              }
            }
          }
        }

        ConfirmDialog {
          id: recoveryConfirm
          anchors.fill: parent
          opened: root.recoveryConfirmOpen
          z: 20
          message: AudioI18n.t("diag.recoveryConfirm.message", "Restart PipeWire and WirePlumber with Omarchy audio recovery? Playback and recording will be interrupted, and a stuck USB device may require authorization to reset.")
          cancelText: AudioI18n.t("common.cancel", "Cancel")
          confirmText: AudioI18n.t("diag.recoveryConfirm.confirm", "Restart audio")
          onCanceled: root.finishRecoveryDialog(false)
          onConfirmed: root.finishRecoveryDialog(true)
        }
      }
    }
  }
}
