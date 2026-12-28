import QtQuick
import QtQuick.Layouts
import qs.Ui
import qs.Commons

AudioRow {
  id: root
  property var definition: null
  property string title: definition ? String(definition.label || "") : ""
  property string description: definition ? String(definition.description || "") : ""
  property bool toggle: false
  property bool checked: false
  property string icon: ""
  property string actionTooltip: title
  property bool actionEnabled: true
  property bool busy: false
  property bool urgentAction: false
  property bool urgentDescription: false
  property bool rowClickable: false
  property string secondaryIcon: ""
  property string secondaryTooltip: ""
  property bool secondaryUrgent: false
  property real meterLevel: -1
  property bool meterDim: false
  readonly property bool canAct: enabled && actionEnabled && !busy
  signal activated()
  signal secondaryActivated()

  bodySpacing: meterLevel >= 0 ? Style.space(7) : 0
  clickable: rowClickable || toggle
  clickEnabled: toggle ? enabled : (actionEnabled && !busy)
  opacity: toggle || rowClickable || meterLevel >= 0 || actionEnabled ? 1 : 0.55
  onClicked: if (!toggle || !busy) activated()
  function activateRow() { if (canAct) activated() }

  RowLayout {
    width: parent.width
    spacing: Style.space(10)
    AudioRowLabels {
      Layout.fillWidth: true
      title: root.title
      subtitle: root.description
      subtitleWrap: root.rowClickable ? Text.NoWrap : Text.WordWrap
      titleColor: root.urgentAction ? root.urgent : root.foreground
      subtitleColor: root.urgentDescription ? root.urgent : Qt.darker(root.foreground, 1.35)
    }
    ToggleSwitch {
      visible: root.toggle
      checked: root.checked
      busy: root.busy
      interactive: false
    }
    AudioIconButton {
      visible: !root.toggle && root.secondaryIcon !== ""
      iconText: root.secondaryIcon
      tooltipText: root.secondaryTooltip
      urgent: root.secondaryUrgent
      enabled: root.canAct
      onClicked: root.secondaryActivated()
    }
    AudioIconButton {
      visible: !root.toggle
      iconText: root.busy ? "󰔟" : root.icon
      tooltipText: root.actionTooltip
      urgent: root.urgentAction
      hasCursor: !root.rowClickable && root.hasCursor
      enabled: root.canAct
      onClicked: root.activated()
    }
  }
  Rectangle {
    visible: root.meterLevel >= 0
    width: parent.width
    height: Math.max(Style.space(5), Style.spacing.xs)
    color: Util.alpha(root.foreground, 0.18)
    opacity: root.meterDim ? 0.35 : 1
    Rectangle {
      anchors.left: parent.left
      height: parent.height
      width: parent.width * Math.max(0, Math.min(1, root.meterLevel))
      color: root.meterLevel >= 0.98 ? root.urgent : root.foreground
      Behavior on width { NumberAnimation { duration: Style.duration(70) } }
    }
  }
}
