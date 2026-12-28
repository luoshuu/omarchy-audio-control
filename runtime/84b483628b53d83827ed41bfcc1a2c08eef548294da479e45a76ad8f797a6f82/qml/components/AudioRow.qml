import QtQuick
import qs.Ui
import qs.Commons
import qs.Commons as Commons

CursorSurface {
  id: root
  default property alias content: body.data
  readonly property bool isAudioRow: !!nav
  property var nav: null
  property int subControlCount: 1
  property color urgent: Commons.Color.urgent
  property real bodySpacing: 0
  property bool clickable: false
  property bool clickEnabled: true
  property bool hoverEnabled: true
  property bool menuReportedOpen: false
  signal clicked()

  width: parent ? parent.width : 0
  implicitHeight: body.implicitHeight + Style.space(18)
  bordered: true
  hasCursor: visible && !!nav && nav.cursorActive && nav.activeRow === root
  onHasCursorChanged: if (hasCursor && nav) nav.ensureCursorVisible(root)
  Component.onDestruction: {
    if (nav && nav.activeRow === root) {
      if (nav.handleActiveRowDestroyed) nav.handleActiveRowDestroyed(root)
      else nav.activeRow = null
    }
    reportMenu(false)
  }

  function activateRow(_ctrl) {}
  function adjustRow(_dx, _ctrl) {}
  function closeRowMenu() {}
  function claimNav() { if (nav) nav.focusRow(root) }
  function reportMenu(open) {
    let next = open === true
    if (menuReportedOpen === next) return
    menuReportedOpen = next
    if (nav && typeof nav.handleMenuToggled === "function") nav.handleMenuToggled(next)
  }

  Connections {
    target: root.nav
    function onCloseAllMenus() { root.closeRowMenu() }
  }
  HoverHandler {
    enabled: root.hoverEnabled
    onHoveredChanged: if (hovered) root.claimNav()
  }
  MouseArea {
    visible: root.clickable
    anchors.fill: parent
    enabled: root.clickEnabled
    cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
    onClicked: root.clicked()
  }
  Column {
    id: body
    x: Style.space(12)
    width: parent.width - Style.space(24)
    anchors.verticalCenter: parent.verticalCenter
    spacing: root.bodySpacing
  }
}
