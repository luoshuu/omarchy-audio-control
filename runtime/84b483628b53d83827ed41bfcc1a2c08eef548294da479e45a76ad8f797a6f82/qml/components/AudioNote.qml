import QtQuick
import qs.Commons
import qs.Commons as Commons

PlainText {
  property bool isError: false
  property bool urgent: false
  visible: text !== ""
  width: parent ? parent.width : 0
  dim: isError || urgent ? 1 : 1.35
  color: urgent ? Commons.Color.urgent : (dim > 1 ? Qt.darker(foreground, dim) : foreground)
  font.pixelSize: Style.font.bodySmall
  wrapMode: Text.WordWrap
}
