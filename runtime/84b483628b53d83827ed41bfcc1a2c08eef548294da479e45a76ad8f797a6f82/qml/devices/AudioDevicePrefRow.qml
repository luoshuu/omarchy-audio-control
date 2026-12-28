import QtQuick
import QtQuick.Layouts
import qs.Ui as Ui
import qs.Commons
import qs.Commons as Commons
import "../components"
import "../core"

AudioRow {
  id: root
  required property string deviceName
  required property string title
  required property bool favorite
  required property bool hidden
  required property bool editingAlias
  required property string aliasValue
  required property bool busy
  property int keyboardControl: 0
  subControlCount: 3
  readonly property bool canEdit: enabled && !busy
  signal aliasEditStarted()
  signal aliasCommitted(string text)
  signal aliasCancelled()
  signal favoriteToggled()
  signal hiddenToggled()

  clickable: !editingAlias
  clickEnabled: !busy
  hoverEnabled: !editingAlias
  onClicked: aliasEditStarted()

  function activateRow(c) {
    if (!busy) (c === 0 ? aliasEditStarted : c === 1 ? favoriteToggled : hiddenToggled)()
  }
  function keyboardTarget(index) { return btnRep.itemAt(index) }

  RowLayout {
    width: parent.width
    spacing: Style.space(10)
    Item {
      Layout.fillWidth: true
      implicitHeight: labels.implicitHeight
      AudioRowLabels {
        id: labels
        width: parent.width
        visible: !root.editingAlias
        title: root.title
        titleColor: root.hidden ? Qt.darker(root.foreground, 1.6) : root.foreground
        strikeTitle: root.hidden
        subtitle: root.deviceName
        subtitleColor: Qt.darker(root.foreground, 1.5)
      }
      Ui.TextField {
        id: aliasField
        visible: root.editingAlias
        enabled: !root.busy
        width: parent.width
        implicitHeight: labels.implicitHeight
        text: root.aliasValue
        maximumLength: 80
        placeholderText: AudioI18n.t("devices.pref.customName", "Custom name")
        onVisibleChanged: {
          if (!visible) return
          text = root.aliasValue
          forceActiveFocus()
          selectAll()
        }
        onAccepted: root.aliasCommitted(text)
        Keys.onEscapePressed: root.aliasCancelled()
      }
    }
    RowLayout {
      spacing: Style.space(4)
      Repeater {
        id: btnRep
        model: root.editingAlias ? [
          { icon: "󰄬", tip: AudioI18n.t("devices.pref.saveName", "Save name"), fg: root.foreground, urgent: false, fn: () => root.aliasCommitted(aliasField.text) },
          { icon: "󰅖", tip: AudioI18n.t("devices.pref.cancelRename", "Cancel renaming"), fg: root.foreground, urgent: true, fn: () => root.aliasCancelled() }
        ] : [
          { icon: "󰏫", tip: AudioI18n.t("devices.pref.rename", "Rename device"), fg: root.foreground, urgent: false, fn: () => root.aliasEditStarted() },
          { icon: root.favorite ? "󰓎" : "󰓒", tip: root.favorite ? AudioI18n.t("devices.pref.removeFavorite", "Remove from favorites") : AudioI18n.t("devices.pref.addFavorite", "Add to favorites"),
            fg: root.favorite ? Commons.Color.accent : root.foreground, urgent: false, fn: () => root.favoriteToggled() },
          { icon: "󰈉", tip: root.hidden ? AudioI18n.t("devices.pref.showDevice", "Show device") : AudioI18n.t("devices.pref.hideDevice", "Hide device"),
            fg: root.hidden ? root.urgent : root.foreground, urgent: true, fn: () => root.hiddenToggled() }
        ]
        delegate: AudioIconButton {
          required property var modelData
          required property int index
          iconText: modelData.icon
          tooltipText: modelData.tip
          foreground: modelData.fg
          urgent: modelData.urgent
          enabled: root.canEdit
          hasCursor: !root.editingAlias && root.hasCursor && root.keyboardControl === index
          onClicked: modelData.fn()
        }
      }
    }
  }
}
