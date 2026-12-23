import QtQuick
import "../components"
import "../core"

AudioDropdownRow {
  id: root
  required property var card
  property int rowIndex: 0
  required property string currentProfile
  signal profileSelected(string profile)

  title: card.bluetooth === true ? AudioI18n.t("bluetooth.codec", "Bluetooth codec") : card.label
  subtitle: card.bluetooth === true ? card.label : ""
  subtitleWrap: Text.Wrap
  subtitleMaxLines: 2
  value: currentProfile
  onSelected: p => root.profileSelected(p)
}
