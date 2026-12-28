import QtQuick
import QtQuick.Controls
import qs.Commons
import qs.Commons as Commons

ScrollBar {
  id: root
  property bool needed: false
  property color foreground: Commons.Color.foreground
  policy: needed ? ScrollBar.AsNeeded : ScrollBar.AlwaysOff
  interactive: false
  width: Style.space(5)
  background: Item { }
  contentItem: Rectangle {
    implicitWidth: Style.space(3)
    radius: 0
    color: root.foreground
    opacity: root.active ? 0.55 : 0.25
  }
}
