import QtQuick
import Quickshell.Services.Pipewire
import "../core"
import "../core/Model.js" as Model

Item {
  id: root
  property var service: null
  property var nodes: []
  readonly property var rules: service && service.stores && service.stores.rules
    ? service.stores.rules : Model.parseAudioRules("")
  property string error: ""
  property bool writing: false
  property bool groupBusy: false
  property string groupError: ""
  property bool destroying: false
  readonly property bool busy: writing || groupBusy || (!!service && service.transactionBusy)
  readonly property bool serviceReady: !!service && service.ready
  Component.onDestruction: destroying = true

  readonly property var outputState: serviceReady && service ? service.outputs : null
  readonly property var nodeGroups: service && service.nodeGroups ? service.nodeGroups
    : Model.classifyAudioNodes(nodes, service ? service.platformHints : null, outputState)
  readonly property var sinks: nodeGroups.sinks
  readonly property var sources: nodeGroups.sources
  readonly property var liveSources: sources.filter(n => Model.usableInputNode(n, serviceReady && service ? service.inputLoopbacks : null, outputState))
  readonly property var routeSources: sources.filter(n => Model.usableInputNode(n, serviceReady && service ? service.recordingRouteLoopbacks : null, outputState))
  readonly property var sinkAvailability: serviceReady && service && service.outputs ? service.outputs.availability : null
  readonly property var playbackStreams: nodeGroups.playbackStreams
  readonly property var recordingStreams: nodeGroups.recordingStreams
  readonly property var outputGroups: rules.outputGroups || []
  readonly property var physicalSinks: sinks.filter(Model.isOutputGroupMemberSink)

  readonly property var graphIndex: {
    let phys = Object.create(null)
    let live = Object.create(null)
    let sinkCount = Object.create(null)
    let srcCount = Object.create(null)
    let groupsBySink = Object.create(null)
    let favSet = Object.create(null)
    let hiddenSet = Object.create(null)
    for (let g of outputGroups.slice(0, 64)) if (g && g.sink && !groupsBySink[g.sink]) groupsBySink[g.sink] = g
    for (let f of rules.devices.favorites) favSet[f] = true
    for (let h of rules.devices.hidden) hiddenSet[h] = true
    let add = (list, map, dir, counts) => {
      for (let i = 0; i < list.length && i < 512; i++) {
        let n = Model.nodeName(list[i])
        if (!n) continue
        if (counts) counts[n] = (counts[n] || 0) + 1
        map[n] = map[n] ? { count: map[n].count + 1, direction: "", node: null } : { count: 1, direction: dir, node: list[i] }
      }
    }
    add(physicalSinks, phys, "", null)
    add(sinks, live, "playback", sinkCount)
    add(routeSources, live, "recording", srcCount)
    return { phys, live, sinkCount, srcCount, groupsBySink, favSet, hiddenSet }
  }
  readonly property var availableApplicationLabels: Model.availableRuleApplicationLabels(playbackStreams, recordingStreams, rules.appRules)
  readonly property var targetOptions: collectOptions([sinks, routeSources], null, "")
  readonly property var outputGroupMemberOptions: memberOptionsFor(null)
  readonly property var managedDevices: buildManagedDevices()
  signal writeFinished(bool success)
  signal groupFinished(string action, string message, bool isError)

  function groupForSink(name) { return graphIndex.groupsBySink[Model.sanitizeIdentifier(String(name || ""), 160)] || null }
  function aliasFor(name) {
    let g = groupForSink(name)
    return g ? String(g.name || "") : String(Model.mapValue(rules.devices.aliases, String(name || ""), "") || "")
  }
  function nodeLabel(node) { return aliasFor(Model.nodeName(node)) || Model.nodeLabel(node, AudioI18n) }
  function isPlatformHidden(name) { return nodeGroups.isPlatformHidden(name) }
  function isHidden(name) { return !groupForSink(name) && !!graphIndex.hiddenSet[String(name || "")] }
  function physInfo(name) { return graphIndex.phys[String(name || "")] || { count: 0, node: null } }
  function liveInfo(name) { return graphIndex.live[String(name || "")] || { count: 0, direction: "", node: null } }
  function groupMembers(group) { return group && group.members ? Model.listSnapshot(group.members).slice(0, 8) : [] }
  function outputGroupAvailable(group, liveDefault) {
    let members = groupMembers(group)
    if (!group || members.length < 2) return false
    let v = liveInfo(group.sink)
    let node = v.count === 1 && v.direction === "playback" ? v.node : null
    if (v.count === 0 && liveDefault && Model.nodeName(liveDefault) === group.sink && isPlatformHidden(group.sink))
      node = liveDefault
    return Model.isManagedOutputGroupSink(node) && members.every(m => physInfo(m).count === 1)
  }
  function outputGroupMemberLevels(group) {
    return groupMembers(group).map(member => {
      let info = physInfo(member)
      let ok = false
      try { ok = info.count === 1 && !!info.node && info.node.ready === true && !!info.node.audio } catch (_e) { }
      return { name: member, label: deviceLabel(member), node: ok ? info.node : null, connected: ok }
    })
  }
  function outputGroupStatusText(group) {
    let members = groupMembers(group)
    if (!group || members.length < 2) return AudioI18n.t("group.status.unavailable", "Unavailable · choose at least two outputs")
    let countText = AudioI18n.formatNumber(members.length)
    let off = members.filter(m => physInfo(m).count === 0).map(deviceLabel)
    if (off.length) return AudioI18n.tnf("group.status.disconnected", members.length, countText, off.join(", "))
    if (members.some(m => physInfo(m).count > 1)) return AudioI18n.tnf("group.status.duplicateName", members.length, countText)
    let v = liveInfo(group.sink)
    if (v.count !== 1 || v.direction !== "playback") return AudioI18n.tnf("group.status.restoring", members.length, countText)
    let pending = service && service.snapshot && Array.isArray(service.snapshot.pendingGroups) ? service.snapshot.pendingGroups : []
    return pending.includes(group.id)
      ? AudioI18n.tnf("group.status.updatePending", members.length, countText)
      : AudioI18n.tnf("group.status.outputs", members.length, countText)
  }
  function deviceLabel(name) {
    let target = String(name || "")
    if (!target) return ""
    let info = liveInfo(target)
    return aliasFor(target) || (info.count === 1 ? Model.nodeLabel(info.node, AudioI18n) : target)
  }
  function targetLabel(name) {
    let label = deviceLabel(name)
    return groupForSink(name) ? AudioI18n.tf("common.outputGroupLabel", label) : label
  }
  function targetIsLive(name) {
    if (Model.isOutputGroupSink(name)) return !!groupForSink(name) && outputGroupAvailable(groupForSink(name))
    let info = liveInfo(name)
    return info.count === 1 && (info.direction !== "playback" || Model.mapValue(sinkAvailability, name, true) !== false)
  }
  function ruleSubtitle(rule) {
    let target = rule ? String(rule.target || "") : ""
    let label = deviceLabel(target) || AudioI18n.t("routing.rule.unknownDevice", "unknown device")
    let live = targetIsLive(target)
    if (rule && rule.direction === "recording")
      return AudioI18n.tf(live ? "routing.rule.recording" : "routing.rule.recordingOffline", label)
    return AudioI18n.tf(live ? "routing.rule.playback" : "routing.rule.playbackOffline", label)
  }
  function uniqueCollect(fn) {
    let out = []
    let seen = Object.create(null)
    fn((key, item) => {
      if (!key || seen[key] || out.length >= 512) return
      seen[key] = true
      out.push(item)
    })
    return out
  }
  function memberOptionsFor(group) {
    return uniqueCollect(add => {
      for (let i = 0; i < physicalSinks.length && i < 512; i++) {
        let name = Model.nodeName(physicalSinks[i])
        if (physInfo(name).count === 1)
          add(name, { value: name, label: deviceLabel(name), description: AudioI18n.t("group.member.connected", "Connected output") })
      }
      for (let m of groupMembers(group))
        add(m, { value: m, label: deviceLabel(m), description: AudioI18n.t("group.member.notConnected", "Not connected") })
    })
  }
  function collectOptions(lists, counts, skip) {
    return uniqueCollect(add => {
      for (let list of lists) {
        for (let i = 0; i < list.length && i < 512; i++) {
          let name = Model.nodeName(list[i])
          if (name && name !== skip && (counts ? counts[name] : liveInfo(name).count) === 1
              && !isHidden(name) && targetIsLive(name))
            add(name, { value: name, label: targetLabel(name) })
        }
      }
    })
  }
  function optionsFor(direction, storedTarget) {
    let rec = direction === "recording"
    let stored = String(storedTarget || "")
    let opts = [{
      value: "",
      label: rec ? AudioI18n.t("route.followDefaultInput", "Follow default input")
        : AudioI18n.t("route.followDefaultOutput", "Follow default output")
    }]
      .concat(collectOptions([rec ? routeSources : sinks], rec ? graphIndex.srcCount : graphIndex.sinkCount, stored))
    return stored ? opts.concat([{ value: stored, label: targetLabel(stored) }]) : opts
  }
  function directionForTarget(name) { return targetIsLive(name) ? liveInfo(name).direction : "" }
  function buildManagedDevices() {
    let list = uniqueCollect(add => {
      let push = (name, liveLabel) => {
        let key = String(name || "")
        if (key && !Model.isOutputGroupSink(key))
          add(key, { name: key, title: root.aliasFor(key) || liveLabel,
            favorite: !!root.graphIndex.favSet[key], hidden: !!root.graphIndex.hiddenSet[key] })
      }
      for (let s of sinks) if (!Model.isOutputGroupSink(s)) push(Model.nodeName(s), Model.nodeLabel(s, AudioI18n))
      for (let s of liveSources) push(Model.nodeName(s), Model.nodeLabel(s, AudioI18n))
      for (let k of rules.devices.favorites.concat(rules.devices.hidden, Object.keys(rules.devices.aliases))) push(k, k)
    })
    return list.sort((a, b) => a.favorite !== b.favorite ? (a.favorite ? -1 : 1) : (a.hidden !== b.hidden ? (a.hidden ? 1 : -1) : 0))
  }
  function write(args) {
    if (busy || !serviceReady) return false
    let spec = {
      "set-app": ["rules.set_app", { app: args[1], direction: args[2], target: args[3] }],
      "del-app": ["rules.delete_app", { app: args[1], direction: args[2] }],
      "set-alias": ["devices.alias", { node: args[1], label: args[2] }],
      "set-flag": ["devices.flag", { node: args[1], flag: args[2], value: args[3] === "true" }]
    }[args[0]]
    if (!spec) return false
    error = ""
    writing = true
    service.call(root, spec[0], spec[1], (_r, err) => {
      root.writing = false
      root.error = err ? err.message : ""
      root.writeFinished(!err)
    })
    return true
  }
  function mutateGroup(action, params, blocked) {
    if (action === "create" || action === "update") params.members = Model.listSnapshot(params.members)
    if (action === "create") params.name = String(params.name || "").trim()
    if (action === "create" && (!params.name || params.members.length < 2)) return
    if (action === "update" && params.members.length < 2)
      return groupFinished(action, AudioI18n.t("group.error.minTwo", "An output group needs at least two devices"), true)
    if (blocked || busy || !serviceReady)
      return groupFinished(action, AudioI18n.t("routing.busyChange", "Another routing change is still finishing"), true)
    groupError = ""
    groupBusy = true
    params.generation = String(service.snapshot.generation || "")
    service.call(root, "groups." + action, params, (_r, err) => {
      root.groupBusy = false
      root.groupError = err ? err.message : ""
      let missing = err && ["group_unavailable", "group_in_use", "member_unavailable"].includes(err.code)
      let okText = action === "create" ? AudioI18n.t("group.status.created", "Created output group")
        : action === "update" ? AudioI18n.t("group.status.updated", "Updated output group")
        : AudioI18n.t("group.status.deleted", "Deleted output group")
      root.groupFinished(action, !err ? okText
        : (err.message || (missing
          ? AudioI18n.t("group.error.missing", "Switch away from the group and make sure every selected output is connected")
          : AudioI18n.t("group.error.updateFailed", "Could not update output group"))), !!err)
    }, { mutating: true, timeout: 35000 })
  }

  PwObjectTracker { objects: root.sinks.concat(root.sources, root.playbackStreams, root.recordingStreams) }
}
