import QtQuick
import "../components"
import "../core"

AudioDropdownRow {
  id: root
  required property string groupName
  required property var selectedMembers
  required property bool busy
  readonly property bool nameFocused: titleFieldControl.activeFocus
  readonly property bool ready: groupName.trim() !== "" && selectedMembers && selectedMembers.length >= 2 && !busy
  signal nameEdited(string value)
  signal membersEdited(var values)
  signal createRequested()
  signal focusExited()

  enabled: !busy
  editableTitle: true
  title: groupName
  titlePlaceholder: AudioI18n.t("group.create.namePlaceholder", "Group name")
  multiple: true
  values: selectedMembers || []
  triggerLabel: AudioI18n.t("group.create.chooseOutputs", "Choose at least two outputs")
  emptyText: AudioI18n.t("group.create.empty", "Connect two outputs to create a group")
  menuEnabled: !busy && options.length >= 2
  actionIcon: "󰐕"
  actionTooltip: AudioI18n.t("group.create.tooltip", "Create output group")
  actionEnabled: ready
  subControlCount: 1
  onTitleEdited: v => nameEdited(v)
  onTitleAccepted: ready ? createRequested() : (dropdownControl.enabled && dropdownControl.toggle())
  onTitleEscaped: focusExited()
  onSelectionChanged: v => membersEdited(v)
  onActionTriggered: createRequested()

  function activateRow() {
    if (groupName.trim() === "") {
      titleFieldControl.forceActiveFocus()
      titleFieldControl.selectAll()
    } else if (!selectedMembers || selectedMembers.length < 2) {
      if (dropdownControl.enabled) dropdownControl.toggle()
    } else if (ready) createRequested()
  }
}
