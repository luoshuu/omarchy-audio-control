import QtQuick
import qs.Commons
import qs.Commons as Commons

Column {
  id: root
  property string title: ""
  property string subtitle: ""
  property bool boldTitle: true
  property bool strikeTitle: false
  property color titleColor: Commons.Color.foreground
  property color subtitleColor: Qt.darker(Commons.Color.foreground, 1.35)
  property int subtitleWrap: Text.NoWrap
  property int subtitleMaxLines: 0
  spacing: Style.space(3)

  PlainText {
    width: parent.width
    text: root.title
    color: root.titleColor
    font.bold: root.boldTitle
    font.strikeout: root.strikeTitle
    elide: Text.ElideRight
  }
  PlainText {
    visible: root.subtitle !== ""
    width: parent.width
    text: root.subtitle
    color: root.subtitleColor
    font.pixelSize: Style.font.caption
    wrapMode: root.subtitleWrap
    maximumLineCount: root.subtitleMaxLines > 0
      ? root.subtitleMaxLines : (root.subtitleWrap === Text.NoWrap ? 1 : 999)
    elide: root.subtitleWrap === Text.NoWrap || root.subtitleMaxLines > 0 ? Text.ElideRight : Text.ElideNone
  }
}
