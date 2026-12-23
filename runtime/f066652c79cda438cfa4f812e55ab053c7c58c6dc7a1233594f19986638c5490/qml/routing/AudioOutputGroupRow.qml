import QtQuick
import QtQuick.Layouts
import qs.Commons
import "../core"
import "../core/Model.js" as Model
import "../components"

AudioDropdownRow {
  id: root
  required property var rulesStore
  required property var group
  readonly property var memberLevels: rulesStore.outputGroupMemberLevels(group)
  readonly property bool available: rulesStore.outputGroupAvailable(group)
  readonly property bool busy: nav ? nav.routingMutation : false
  readonly property bool memberVolumeBusy: nav ? (nav.audioMutationBusy || nav.routingMutation) : false
  readonly property real volumeMaximum: nav && nav.outputOverdrive ? 1.5 : 1

  bodySpacing: Style.space(9)
  title: group ? String(group.name || "") : ""
  subtitle: rulesStore.outputGroupStatusText(group)
  subtitleColor: available ? Qt.darker(foreground, 1.35) : urgent
  multiple: true
  values: group && group.members ? group.members : []
  options: rulesStore.memberOptionsFor(group)
  triggerLabel: AudioI18n.t("group.row.chooseOutputs", "Choose outputs")
  emptyText: AudioI18n.t("group.row.empty", "No physical outputs available")
  menuEnabled: !busy
  actionIcon: "󰆴"
  actionTooltip: AudioI18n.t("group.row.deleteTooltip", "Delete output group")
  actionUrgent: true
  keyboardControl: nav ? nav.routingControl : 0
  actionControlIndex: memberLevels.length + 1
  subControlCount: 2 + memberLevels.length

  onSelectionChanged: v => {
    if (group) rulesStore.mutateGroup("update",
      { id: String(group.id || ""), name: String(group.name || ""), members: v }, busy)
  }
  onActionTriggered: {
    if (group) rulesStore.mutateGroup("delete", { id: String(group.id || "") }, busy)
  }

  function keyboardTarget(index) {
    return index === actionControlIndex ? actionButtonControl
      : (index > 0 ? memberRepeater.itemAt(index - 1) : dropdownControl)
  }
  function adjustRow(dx, c) {
    if (c < 1 || c > memberLevels.length || memberVolumeBusy || !nav) return
    let d = memberLevels[c - 1]
    if (d && d.connected && d.node)
      nav.setOutputGroupMemberVolume(d.node, Math.max(0, Math.min(volumeMaximum, Model.readNodeVolume(d.node) + dx * 0.05)))
  }

  Column {
    id: memberColumn
    width: parent.width
    visible: root.memberLevels.length > 0
    spacing: Style.space(6)
    Rectangle {
      width: parent.width
      height: 1
      color: Util.alpha(root.foreground, 0.14)
    }
    RowLayout {
      width: parent.width
      PlainText {
        Layout.fillWidth: true
        text: AudioI18n.t("group.row.memberLevels", "MEMBER LEVELS")
        font.pixelSize: Style.font.caption
        font.bold: true
      }
      PlainText {
        text: AudioI18n.t("group.row.sharedVolume", "SHARED DEVICE VOLUME")
        dim: 1.4
        font.pixelSize: Style.font.caption
      }
    }
    Repeater {
      id: memberRepeater
      model: root.memberLevels.length
      delegate: Column {
        id: mItem
        required property int index
        readonly property var desc: root.memberLevels[index]
        readonly property bool connected: !!desc && desc.connected === true
        readonly property real curVol: connected ? Model.readNodeVolume(desc.node) : 0
        width: memberColumn.width
        spacing: Style.space(4)
        RowLayout {
          width: parent.width
          spacing: Style.space(12)
          PlainText {
            Layout.fillWidth: true
            text: mItem.desc ? String(mItem.desc.label || mItem.desc.name || AudioI18n.t("common.output", "Output"))
              : AudioI18n.t("common.output", "Output")
            dim: mItem.connected ? 1 : 1.4
            font.pixelSize: Style.font.bodySmall
            font.bold: true
            elide: Text.ElideRight
          }
          PlainText {
            text: mItem.connected
              ? AudioI18n.tf("common.percent", AudioI18n.formatNumber(Math.round((mSlider.dragging ? mSlider.liveValue : mItem.curVol) * 100)))
              : AudioI18n.t("group.row.offline", "OFFLINE")
            color: mItem.connected ? Qt.darker(root.foreground, 1.35) : root.urgent
            font.pixelSize: Style.font.caption
            font.bold: true
          }
        }
        AudioSlider {
          id: mSlider
          wheelAdjustsSliders: !!root.nav && root.nav.wheelAdjustsSliders
          width: parent.width
          maximum: root.volumeMaximum
          tickCount: root.volumeMaximum > 1 ? 7 : 5
          value: mItem.curVol
          enabled: root.enabled && mItem.connected && !root.memberVolumeBusy
          hasCursor: root.hasCursor && root.keyboardControl === mItem.index + 1
          opacity: enabled ? 1 : 0.45
          onMoved: v => { if (root.nav) root.nav.setOutputGroupMemberVolume(mItem.desc.node, v) }
          onReleased: v => { if (root.nav) root.nav.setOutputGroupMemberVolume(mItem.desc.node, v) }
        }
      }
    }
  }
}
