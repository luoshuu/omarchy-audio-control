import QtQuick
import qs.Commons
import qs.Commons as Commons

Text {
  property var bar: null
  property color foreground: bar ? bar.foreground : Commons.Color.foreground
  property real dim: 1
  textFormat: Text.PlainText
  color: dim > 1 ? Qt.darker(foreground, dim) : foreground
  font.family: bar ? bar.fontFamily : Style.font.family
  font.pixelSize: Style.font.body
}
