import QtQuick
import qs.Ui
import qs.Commons
import qs.Commons as Commons
import "../core"

Item {
  id: root
  property QtObject bar: null
  property real value: 0
  property real minimum: 0
  property real maximum: 1
  property real step: 0.05
  property bool wheelAdjustsSliders: false
  property bool hasCursor: false
  property bool dragging: false
  property real liveValue: value
  property real wheelAccumulator: 0
  property int tickCount: 0
  property bool meterEnabled: false
  property real meterLevel: 0
  property real meterHold: 0
  property bool meterAlert: false
  property color meterAlertColor: Commons.Color.urgent
  readonly property real trackHeight: Math.max(4, Math.round(Style.spacing.controlHeight * 0.11))
    + (meterEnabled ? Math.max(2, Style.space(2)) : 0)
  readonly property real knobSize: Math.max(14, Math.round(Style.spacing.controlHeight * 0.38))
  readonly property color fg: bar ? bar.foreground : Commons.Color.foreground
  readonly property color bg: bar ? bar.background : Commons.Color.background
  readonly property color meterColor: meterAlert ? meterAlertColor : fg
  readonly property real range: Math.max(0.0001, maximum - minimum)
  readonly property real progress: Math.max(0, Math.min(1, (liveValue - minimum) / range))
  readonly property bool mirrored: LayoutMirroring.enabled
  readonly property bool rounded: Style.cornerRadius > 0
  signal moved(real value)
  signal released(real value)
  signal rightClicked()

  Accessible.role: Accessible.Slider
  Accessible.name: AudioI18n.t("slider.level", "Level")
  Accessible.description: AudioI18n.tf("common.percent", AudioI18n.formatNumber(Math.round(progress * 100)))
  implicitWidth: Style.space(200)
  implicitHeight: Math.max(Style.space(22), knobSize + Style.spacing.md)
  onEnabledChanged: if (!enabled) cancelDrag()
  onVisibleChanged: if (!visible) cancelDrag()
  onValueChanged: {
    if (dragging || (settleTimer.running && Math.abs(value - liveValue) > Math.max(0.015, step * 0.4))) return
    settleTimer.stop()
    liveValue = value
  }

  function trackX(f) { return track.x + track.width * (mirrored ? 1 - f : f) }
  function setLive(v) {
    liveValue = Math.max(minimum, Math.min(maximum, v))
    moved(liveValue)
  }
  function cancelDrag() {
    settleTimer.stop()
    pointer.touchDrag = dragging = false
    liveValue = value
  }

  component Ease: NumberAnimation {
    duration: Style.duration(140)
    easing.type: Easing.OutCubic
  }
  component Tick: Rectangle {
    width: Math.max(1, Style.space(2))
    height: track.height + Style.space(4)
    radius: root.rounded ? width / 2 : 0
    anchors.verticalCenter: track.verticalCenter
  }
  component Bar: Rectangle {
    anchors.verticalCenter: track.verticalCenter
    anchors.left: track.left
    height: track.height
    radius: track.radius
  }

  Timer {
    id: settleTimer
    interval: 350
    onTriggered: if (!root.dragging) root.liveValue = root.value
  }
  Rectangle {
    id: track
    anchors.verticalCenter: parent.verticalCenter
    x: root.knobSize / 2
    width: parent.width - root.knobSize
    height: root.trackHeight
    radius: root.rounded ? height / 2 : 0
    color: Style.selectedFillFor(root.fg, Commons.Color.accent)
  }
  Bar {
    color: root.meterEnabled ? Util.alpha(root.fg, 0.38) : root.fg
    width: track.width * root.progress
    Behavior on width {
      enabled: !root.dragging
      Ease {}
    }
  }
  Bar {
    visible: root.meterEnabled
    width: track.width * Math.max(0, Math.min(1, root.meterLevel))
    color: root.meterColor
    Behavior on width { NumberAnimation { duration: Style.duration(70) } }
  }
  Tick {
    visible: root.meterEnabled && root.meterHold > 0.02
    x: Math.max(track.x, Math.min(track.x + track.width - width, root.trackX(Math.min(1, root.meterHold)) - width / 2))
    color: root.meterHold >= 0.98 ? root.meterAlertColor : root.meterColor
  }
  Repeater {
    model: root.tickCount > 1 ? root.tickCount : 0
    delegate: Tick {
      required property int index
      color: root.bg
      x: root.trackX(index / (root.tickCount - 1)) - width / 2
    }
  }
  BorderSurface {
    width: root.knobSize
    height: root.knobSize
    radius: root.rounded ? root.knobSize / 2 : 0
    color: root.fg
    borderSpec: Border.flat(root.bg, Math.max(1, Style.space(2)))
    anchors.verticalCenter: track.verticalCenter
    x: root.trackX(root.progress) - width / 2
    scale: pointer.containsMouse || root.dragging ? 1.12 : 1
    Behavior on x {
      enabled: !root.dragging
      Ease {}
    }
    Behavior on scale { Ease { duration: Style.duration(110) } }
  }
  Rectangle {
    anchors.fill: parent
    radius: Style.cornerRadius
    color: "transparent"
    border.color: root.fg
    border.width: root.hasCursor ? 1 : 0
  }
  MouseArea {
    id: pointer
    z: 1000
    anchors.fill: parent
    hoverEnabled: true
    cursorShape: Qt.PointingHandCursor
    acceptedButtons: Qt.LeftButton | Qt.RightButton
    preventStealing: true
    property bool touchDrag: false
    function applyX(x) {
      let f = track.width > 0 ? Math.max(0, Math.min(1, (x - track.x) / track.width)) : 0
      root.setLive(root.minimum + (root.mirrored ? 1 - f : f) * root.range)
    }
    onPressed: m => {
      if (m.button !== Qt.LeftButton) return
      settleTimer.stop()
      touchDrag = m.source !== Qt.MouseEventNotSynthesized
      root.dragging = true
      applyX(m.x)
    }
    onPositionChanged: m => {
      if (!root.dragging) return
      let real = m.source === Qt.MouseEventNotSynthesized
      if (!pointer.pressed || (real && !(m.buttons & Qt.LeftButton) && !touchDrag)) return root.cancelDrag()
      if (!real || (m.buttons & Qt.LeftButton)) applyX(m.x)
    }
    onReleased: m => {
      if (m.button !== Qt.LeftButton || !root.dragging) return
      touchDrag = root.dragging = false
      root.released(root.liveValue)
      settleTimer.restart()
    }
    onCanceled: root.cancelDrag()
    onClicked: m => { if (m.button === Qt.RightButton) root.rightClicked() }
    onWheel: w => {
      if (!root.wheelAdjustsSliders || root.dragging || !w.angleDelta.y) {
        w.accepted = false
        return
      }
      let info = Util.wheelSteps(root.wheelAccumulator, w.angleDelta.y)
      root.wheelAccumulator = info.remainder
      if (!info.steps) return
      root.setLive(root.liveValue + info.steps * root.step)
      root.released(root.liveValue)
      settleTimer.restart()
    }
  }
}
