import QtQuick
import QtQuick.Layouts
import qs.Ui
import qs.Commons
import "../core"

AudioRow {
  id: root
  property string title: ""
  property string subtitle: ""
  property color subtitleColor: Qt.darker(foreground, 1.35)
  property int subtitleWrap: Text.NoWrap
  property int subtitleMaxLines: 0
  property bool editableTitle: false
  property string titlePlaceholder: ""
  property bool multiple: false
  property string value: ""
  property var values: []
  property var options: []
  property string triggerLabel: AudioI18n.t("dropdown.chooseOption", "Choose an option")
  property string emptyText: AudioI18n.t("dropdown.noOptions", "No options available")
  property bool menuEnabled: true
  property bool resetVisible: false
  property string resetLabel: AudioI18n.t("common.reset", "Reset")
  property string actionIcon: ""
  property string actionTooltip: ""
  property bool actionUrgent: false
  property bool actionEnabled: menuEnabled
  property int keyboardControl: 0
  property int actionControlIndex: 1
  readonly property bool hasAction: actionIcon !== ""
  readonly property alias titleFieldControl: titleField
  readonly property alias dropdownControl: dropdown
  readonly property alias actionButtonControl: actionButton
  subControlCount: hasAction ? 2 : 1
  signal titleEdited(string value)
  signal titleAccepted()
  signal titleEscaped()
  signal selected(string value)
  signal selectionChanged(var values)
  signal resetRequested()
  signal actionTriggered()

  onTitleChanged: if (editableTitle && titleField.text !== title) titleField.text = title
  function closeRowMenu() { dropdown.close() }
  function activateRow(c) {
    if (hasAction && c === actionControlIndex) {
      if (enabled && actionEnabled) actionTriggered()
    } else if (c === 0 && dropdown.enabled) dropdown.toggle()
  }
  function keyboardTarget(index) { return hasAction && index === actionControlIndex ? actionButton : dropdown }

  RowLayout {
    width: parent.width
    spacing: root.hasAction ? Style.space(10) : Style.space(16)
    AudioRowLabels {
      visible: !root.editableTitle
      Layout.preferredWidth: Math.max(Style.space(root.hasAction ? 150 : 180),
        parent.width * (root.hasAction ? 0.28 : 0.4) - (root.hasAction ? actionButton.width + parent.spacing * 2 : 0))
      title: root.title
      subtitle: root.subtitle
      subtitleColor: root.subtitleColor
      subtitleWrap: root.subtitleWrap
      subtitleMaxLines: root.subtitleMaxLines
    }
    TextField {
      id: titleField
      visible: root.editableTitle
      Layout.preferredWidth: Math.max(Style.space(150), parent.width * 0.28)
      text: root.title
      maximumLength: 48
      placeholderText: root.titlePlaceholder
      onTextEdited: root.titleEdited(text)
      onAccepted: root.titleAccepted()
      Keys.onEscapePressed: {
        focus = false
        root.titleEscaped()
      }
      onActiveFocusChanged: if (activeFocus) root.claimNav()
    }
    AudioDropdown {
      id: dropdown
      Layout.fillWidth: true
      multiple: root.multiple
      triggerLabel: root.triggerLabel
      emptyText: root.emptyText
      value: root.value
      values: root.values
      options: root.options
      hasCursor: root.hasCursor && (!root.hasAction || root.keyboardControl === 0)
      enabled: root.menuEnabled
      onHovered: on => { if (on) root.claimNav() }
      onChanged: v => root.selected(v)
      onSelectionChanged: v => root.selectionChanged(v)
      onPopupOpenChanged: root.reportMenu(popupOpen)
    }
    Button {
      visible: root.resetVisible
      enabled: root.menuEnabled
      text: root.resetLabel
      tooltipText: AudioI18n.t("pcm.resetTooltip", "Restore Auto and restart WirePlumber")
      onClicked: root.resetRequested()
    }
    AudioIconButton {
      id: actionButton
      visible: root.hasAction
      iconText: root.actionIcon
      tooltipText: root.actionTooltip
      urgent: root.actionUrgent
      enabled: root.enabled && root.actionEnabled
      hasCursor: root.hasCursor && root.keyboardControl === root.actionControlIndex
      onClicked: root.actionTriggered()
    }
  }
}
