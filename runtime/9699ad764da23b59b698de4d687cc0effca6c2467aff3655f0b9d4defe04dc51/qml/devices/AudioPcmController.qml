import QtQuick
import "../core"
import "../core/Model.js" as Model

Item {
  id: root
  property var service: null
  property bool active: false
  readonly property bool available: !!service && service.ready && (service.capabilities || []).includes("pcm.probe")
  readonly property bool servicePcmBusy: !!service && !!service.snapshot && service.snapshot.operation === "pcm.set"
  readonly property var liveDevices: available ? service.pcmDevices || [] : []
  readonly property var devices: {
    let result = liveDevices.slice()
    let seen = Object.create(null)
    for (let d of result) seen[d.name] = true
    for (let name of Object.keys(saved).concat(pendingResets)) {
      if (seen[name]) continue
      seen[name] = true
      result.push({ name, label: name, identity: null })
    }
    return result
  }
  property var saved: ({})
  property var pendingResets: []
  property var probed: ({})
  property bool loading: false
  property bool busy: false
  property bool destroying: false
  property string status: ""
  property bool statusIsError: false
  Component.onDestruction: destroying = true

  onActiveChanged: if (active) read()
  onServicePcmBusyChanged: if (!servicePcmBusy) read()
  onAvailableChanged: {
    if (available) return read()
    saved = ({})
    probed = ({})
    pendingResets = []
    loading = busy = false
  }
  onLiveDevicesChanged: {
    let current = ({})
    for (let d of liveDevices) if (Model.hasOwn(probed, deviceKey(d))) current[deviceKey(d)] = probed[deviceKey(d)]
    probed = current
  }

  function deviceKey(d) { return d.identity ? d.identity.generation + ":" + d.identity.id + ":" + d.identity.serial : "" }
  function modeKey(m) { return m ? m.rate + ":" + m.format : "auto" }
  function modeLabel(m) {
    let i18n = typeof AudioI18n !== "undefined" ? AudioI18n : null
    let fmts = {
      S16LE: i18n ? i18n.t("pcm.format.s16", "16-bit") : "16-bit",
      S24LE: i18n ? i18n.t("pcm.format.s24", "24-bit packed") : "24-bit packed",
      S24_32LE: i18n ? i18n.t("pcm.format.s24_32", "24-bit in 32 bits") : "24-bit in 32 bits",
      S32LE: i18n ? i18n.t("pcm.format.s32", "32-bit") : "32-bit"
    }
    let rateText = i18n ? i18n.formatNumber(m.rate / 1000) : String(m.rate / 1000)
    let fmtText = Model.mapValue(fmts, m.format, String(m.format || ""))
    return i18n ? i18n.tf("pcm.modeLabel", rateText, fmtText) : (rateText + " kHz · " + fmtText)
  }
  function modeFor(d) { return Model.mapValue(saved, d.name, null) }
  function resetPending(d) { return pendingResets.includes(d.name) }
  function options(d) {
    let i18n = typeof AudioI18n !== "undefined" ? AudioI18n : null
    let selected = modeFor(d)
    let modes = Model.mapValue(probed, deviceKey(d), [])
    let values = [{ value: "auto", label: i18n ? i18n.t("pcm.auto", "Auto") : "Auto" }]
      .concat(modes.map(m => ({ value: modeKey(m), label: modeLabel(m) })))
    if (selected && !modes.some(m => modeKey(m) === modeKey(selected)))
      values.push({ value: modeKey(selected), label: modeLabel(selected) })
    if (d.identity) values.push({ value: "probe", label: i18n ? i18n.t("pcm.checkSupported", "Check supported formats") : "Check supported formats", action: true })
    return values
  }
  function read() {
    if (!active || !available || loading || servicePcmBusy) return
    loading = true
    service.call(root, "pcm.read", { includePending: true }, (result, failure) => {
      root.loading = false
      if (failure) {
        root.status = failure.message
        root.statusIsError = true
      } else {
        root.saved = result.overrides || result
        root.pendingResets = result.pendingResets || []
      }
    }, { mutating: false })
  }
  function choose(device, key) {
    if (!available || busy || loading || service.transactionBusy) return
    let probe = key === "probe" && device.identity
    let mode = key === "auto" ? null : Model.mapValue(probed, deviceKey(device), []).find(c => root.modeKey(c) === key)
    if (!probe && (key === "auto" ? (!modeFor(device) && !resetPending(device)) : !mode)) return
    let i18n = typeof AudioI18n !== "undefined" ? AudioI18n : null
    busy = true
    statusIsError = false
    status = probe ? "" : (i18n ? i18n.t("pcm.restarting", "Restarting WirePlumber to apply the PCM setting") : "Restarting WirePlumber to apply the PCM setting")
    if (probe) return service.call(root, "pcm.probe", { identity: device.identity }, (modes, err) => {
      root.busy = false
      root.statusIsError = !!err
      if (err) root.status = err.message
      else {
        root.probed = Object.assign({}, root.probed, { [root.deviceKey(device)]: modes })
        root.status = modes.length
          ? (i18n ? i18n.t("pcm.chooseSupported", "Choose a supported PCM format") : "Choose a supported PCM format")
          : (i18n ? i18n.t("pcm.noneFound", "No supported PCM formats were found") : "No supported PCM formats were found")
      }
    }, { mutating: false })
    service.call(root, "pcm.set", { name: device.name, identity: device.identity, mode }, (res, err) => {
      root.busy = false
      root.statusIsError = !!err || res.outcome !== "applied"
      root.status = err ? err.message : res.message || (mode === null
        ? (i18n ? i18n.t("pcm.resetApplied", "PCM reset to Auto") : "PCM reset to Auto")
        : (i18n ? i18n.t("pcm.settingApplied", "PCM setting applied") : "PCM setting applied"))
      root.read()
    }, { timeout: 30000 })
  }
}
