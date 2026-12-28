import QtQuick
import qs.Ui
import qs.Commons

Column {
  id: root
  default property alias content: body.data
  required property string title
  property string description: ""
  property bool separator: false
  property real bodySpacing: Style.space(8)
  width: parent ? parent.width : 0
  spacing: Style.space(18)

  PanelSeparator { visible: root.separator }
  Column {
    id: body
    width: parent.width
    spacing: root.bodySpacing
    PanelSectionHeader { text: root.title }
    AudioNote { text: root.description }
  }
}
