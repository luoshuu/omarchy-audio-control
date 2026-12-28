import QtQuick
import QtQuick.Layouts
import Quickshell.Services.Pipewire
import qs.Ui
import qs.Commons
import qs.Commons as Commons
import "../core"
import "../core/Model.js" as Model

Column {
  id: root
  required property var panel
  required property string mode
  required property var nodes
  readonly property var p: panel
  readonly property var bar: p.bar
  readonly property bool isMixer: mode === "output" || mode === "input"
  readonly property bool isOut: mode === "output"
  readonly property bool isRec: mode === "recording"
  readonly property bool hasDevice: isOut ? p.hasOutput : p.hasInput
  readonly property bool collapsed: isOut ? p.outputDevicesCollapsed : p.inputDevicesCollapsed
  readonly property bool alertActive: mode === "input" && p.inputClipping
  readonly property string gen: p.nodeGeneration
  readonly property bool sliderDragging: masterSlider.dragging
  readonly property real sliderLiveValue: masterSlider.liveValue

  visible: isOut || nodes.length > 0 || (mode === "input" && p.hasInput)
  width: parent ? parent.width : 0
  spacing: Style.space(6)
  onNodesChanged: rows.sync()
  onGenChanged: rows.sync()
  function itemAt(index) { return streamRep.itemAt(index) }
  function syncModel() { rows.sync() }

  // Keep delegates alive when nodes appear, disappear, or reorder; store string keys only.
  ListModel {
    id: rows
    property var objects: ({})
    function nodeForKey(key) { return Model.mapValue(objects, key, null) }
    function sync() {
      let next = {}
      let keys = []
      for (let i = 0; i < root.nodes.length && i < 4096; i++) {
        let id = Model.nodeObjectId(root.nodes[i])
        let key = id ? root.gen + ":" + id + ":" + Model.nodeSerial(root.nodes[i]) : ""
        if (!key || Model.hasOwn(next, key)) continue
        next[key] = root.nodes[i]
        keys.push(key)
      }
      if (Object.keys(objects).length !== keys.length || keys.some(k => Model.mapValue(objects, k, null) !== next[k]))
        objects = next
      for (let r = 0; r < keys.length; r++) {
        if (r < count && get(r).nodeKey === keys[r]) continue
        let found = -1
        for (let l = r + 1; l < count && found < 0; l++) if (get(l).nodeKey === keys[r]) found = l
        if (found >= 0) move(found, r, 1)
        else insert(r, { nodeKey: keys[r] })
      }
      if (count > keys.length) remove(keys.length, count - keys.length)
    }
  }

  component SecText: PlainText { bar: root.bar }
  component LevelSlider: AudioSlider {
    signal levelChanged(real v)
    Layout.fillWidth: true
    wheelAdjustsSliders: root.p.wheelAdjustsSliders
    bar: root.bar
    meterAlertColor: root.p.urgent
    onMoved: v => levelChanged(v)
    onReleased: v => levelChanged(v)
  }
  component PctLabel: SecText {
    dim: 1.45
    font.pixelSize: Style.font.caption
    font.bold: true
    Layout.preferredWidth: Style.space(36)
    horizontalAlignment: Text.AlignRight
  }
  component DeviceTile: CursorSurface {
    id: tile
    property var node: null
    property int tileIndex: 0
    property bool summary: false
    property bool clickable: true
    property string badgeText: ""
    signal activated()
    width: root.width
    implicitHeight: inner.implicitHeight + Style.spacing.xl
    foreground: root.bar.foreground
    hasCursor: root.p.cursorActive && root.p.focusSection === root.mode && root.p.selectedIndex === tileIndex && clickable
    onHasCursorChanged: if (hasCursor) root.p.ensureCursorVisible(tile)
    RowLayout {
      id: inner
      x: Style.space(6)
      width: parent.width - Style.space(12)
      anchors.verticalCenter: parent.verticalCenter
      spacing: Style.space(8)
      SecText {
        text: root.isOut ? Model.sinkGlyph(tile.node) : Model.sourceGlyph(tile.node)
        font.pixelSize: Style.font.title
        Layout.preferredWidth: Style.space(22)
        horizontalAlignment: Text.AlignHCenter
      }
      SecText {
        text: tile.node ? root.p.rulesStore.nodeLabel(tile.node)
          : (root.isOut ? AudioI18n.t("panel.noOutput", "No output") : AudioI18n.t("panel.noInput", "No input"))
        font.bold: tile.summary || tile.current
        elide: Text.ElideRight
        Layout.fillWidth: true
      }
      SecText {
        visible: tile.badgeText !== ""
        text: tile.badgeText
        color: tile.summary ? Qt.darker(root.bar.foreground, 1.4) : Commons.Color.accent
        font.pixelSize: Style.font.caption
        font.bold: true
      }
      SecText {
        visible: tile.summary && tile.clickable
        text: "󰅀"
        dim: 1.2
      }
    }
    MouseArea {
      anchors.fill: parent
      enabled: tile.clickable
      hoverEnabled: tile.clickable
      cursorShape: Qt.PointingHandCursor
      onContainsMouseChanged: if (containsMouse) root.p.claimCursor(root.mode, tile.tileIndex)
      onClicked: tile.activated()
    }
  }

  PanelSeparator { foreground: root.bar.foreground }
  RowLayout {
    width: parent.width
    PanelSectionHeader {
      Layout.fillWidth: true
      text: ({
        output: AudioI18n.t("panel.section.output", "OUTPUT"),
        input: AudioI18n.t("panel.section.input", "INPUT"),
        streams: AudioI18n.t("panel.section.playback", "PLAYBACK"),
        recording: AudioI18n.t("panel.section.recording", "RECORDING")
      })[root.mode]
      foreground: root.bar.foreground
      fontFamily: root.bar.fontFamily
    }
    SecText {
      visible: root.alertActive
      text: AudioI18n.t("panel.clipping", "CLIPPING")
      color: root.p.urgent
      font.pixelSize: Style.font.caption
      font.bold: true
      Layout.rightMargin: Style.space(6)
    }
  }

  CursorSurface {
    id: sliderRow
    readonly property real vol: root.isOut ? root.p.outputVolume : root.p.inputVolume
    readonly property bool muted: root.isOut ? root.p.outputMuted : root.p.inputMuted
    visible: root.isMixer && (root.isOut || root.hasDevice)
    width: parent.width
    height: masterSlider.implicitHeight + Style.spacing.controlGap
    hasCursor: root.p.cursorActive && root.p.focusSection === root.mode && root.p.selectedIndex === -1
    onHasCursorChanged: if (hasCursor) root.p.ensureCursorVisible(sliderRow)
    foreground: root.bar.foreground
    outline: true
    RowLayout {
      x: Style.space(6)
      width: parent.width - Style.space(12)
      height: parent.height
      spacing: Style.space(4)
      LevelSlider {
        id: masterSlider
        Layout.fillHeight: true
        maximum: root.isOut ? root.p.outputVolumeMaximum : 1
        value: sliderRow.vol
        opacity: sliderRow.muted ? 0.5 : 1
        enabled: root.hasDevice && !root.p.directDeviceMutationBusy
        meterEnabled: !root.isOut && root.p.inputPeakSupported
        meterLevel: root.isOut ? 0 : root.p.inputPeakLevel
        meterHold: root.isOut ? 0 : root.p.inputPeakHold
        meterAlert: root.alertActive
        onLevelChanged: v => root.isOut ? root.p.setOutputVolume(v) : root.p.clampVolumeFor(root.p.source, v, 1, root.p.inputVolume)
        onRightClicked: root.isOut ? root.p.toggleOutputMute() : root.p.toggleInputMute()
      }
      PctLabel {
        text: root.isOut && !root.hasDevice ? "—"
          : AudioI18n.tf("common.percent", AudioI18n.formatNumber(Math.round((masterSlider.dragging ? masterSlider.liveValue : sliderRow.vol) * 100)))
        color: root.alertActive ? root.p.urgent : Qt.darker(root.bar.foreground, 1.4)
        opacity: sliderRow.muted ? 0.5 : 1
      }
    }
    HoverHandler { onHoveredChanged: if (hovered) root.p.claimCursor(root.mode, -1) }
  }

  DeviceTile {
    readonly property bool canExpand: root.isOut ? root.p.outputDevicesExpandable : root.p.inputDevicesExpandable
    visible: root.isMixer && root.collapsed
    summary: true
    node: root.isOut ? root.p.activeOutputRowNode : root.p.activeInputRowNode
    clickable: canExpand
    badgeText: canExpand ? AudioI18n.formatNumber(root.nodes.length) : ""
    onActivated: root.p.toggleDeviceList(root.mode)
  }

  Repeater {
    model: root.isMixer ? rows : null
    delegate: DeviceTile {
      id: devRow
      required property int index
      required property string nodeKey
      visible: !root.collapsed
      tileIndex: index
      node: rows.nodeForKey(nodeKey)
      current: Model.nodeName(node) !== ""
        && Model.nodeName(node) === (root.isOut ? root.p.preferredOutputName : root.p.preferredInputName)
      badgeText: root.isOut && Model.isOutputGroupSink(node) ? AudioI18n.t("panel.groupBadge", "GROUP") : ""
      onActivated: {
        if (root.isOut) root.p.setDefaultSink(devRow.node)
        else root.p.setDefaultSource(devRow.node)
        if (root.isOut) root.p.outputDevicesExpanded = false
        else root.p.inputDevicesExpanded = false
      }
    }
  }

  Repeater {
    id: streamRep
    model: !root.isMixer ? rows : null
    delegate: CursorSurface {
      id: row
      required property int index
      required property string nodeKey
      property bool popupReportedOpen: false
      readonly property int rowIndex: index
      readonly property string routeSection: root.mode
      readonly property var node: rows.nodeForKey(nodeKey)
      readonly property bool ready: root.p.mutableAudioNode(node)
      readonly property real volume: ready ? Model.readNodeVolume(node) : 0
      readonly property bool muted: ready && Model.readNodeMuted(node, false)
      readonly property real volMax: root.isRec ? 1.5 : root.p.outputVolumeMaximum
      readonly property var curRoute: root.p.lookupRoute(node, root.isRec ? "recording" : "playback")
      readonly property var routeOpts: root.isRec ? root.p.recordingInputOptions : root.p.streamOutputOptions
      readonly property bool routeMenuAvailable: Model.streamCanChangeDestination(
        routeOpts, curRoute ? String(curRoute.target || "") : "", curRoute ? curRoute.mode : "")
      readonly property real meterLevel: !ready ? 0 : Model.audioMeterLevel(
        peakMonitor.peaks, node && node.audio ? node.audio.volumes : null, peakMonitor.peak, volume, muted)
      readonly property string pos: root.bar ? root.bar.position : "left"

      width: root.width
      implicitHeight: col.implicitHeight + Style.spacing.xl
      hasCursor: root.p.cursorActive && root.p.focusSection === root.mode && root.p.selectedIndex === index
      foreground: root.bar.foreground
      onHasCursorChanged: if (hasCursor) root.p.ensureCursorVisible(row)
      Component.onDestruction: reportPopup(false)
      function toggleOutputMenu() { if (routeMenuAvailable && routeDropdown.enabled) routeDropdown.toggle() }
      function reportPopup(open) {
        if (popupReportedOpen === !!open) return
        popupReportedOpen = !!open
        root.p.handleStreamPopupToggled(popupReportedOpen)
      }

      PwNodePeakMonitor {
        id: peakMonitor
        node: root.p.opened && row.ready ? row.node : null
        enabled: root.p.opened && row.ready
      }
      Column {
        id: col
        x: Style.space(6)
        width: parent.width - Style.space(12)
        anchors.verticalCenter: parent.verticalCenter
        spacing: Style.space(2)
        Item {
          width: parent.width
          height: hdr.implicitHeight
          RowLayout {
            id: hdr
            anchors.fill: parent
            spacing: Style.space(8)
            Item {
              id: muteIcon
              Layout.preferredWidth: Style.space(22)
              Layout.preferredHeight: Style.font.title
              opacity: row.muted ? 0.5 : 1
              Image {
                id: appIcon
                anchors.centerIn: parent
                width: Style.font.title
                height: Style.font.title
                fillMode: Image.PreserveAspectFit
                sourceSize: Qt.size(Math.round(width * Screen.devicePixelRatio), Math.round(height * Screen.devicePixelRatio))
                source: root.p.streamIconSource(row.node)
                asynchronous: true
                visible: status === Image.Ready
              }
              SecText {
                visible: !appIcon.visible
                anchors.centerIn: parent
                text: root.isRec ? (row.muted ? "󰍭" : "󰍬") : (row.muted ? "󰝟" : "󰕾")
                font.pixelSize: Style.font.title
              }
              MouseArea {
                anchors.fill: parent
                enabled: !root.p.directDeviceMutationBusy
                cursorShape: Qt.PointingHandCursor
                onClicked: if (row.ready) root.p.toggleAudioNodeMute(row.node)
              }
            }
            SecText {
              Layout.maximumWidth: hdr.width - muteIcon.width - Style.space(8) - (chevron.visible ? chevron.width + Style.space(4) : 0)
              text: root.isRec ? Model.recordingStreamLabel(row.node, AudioI18n)
                : Model.streamLabel(row.node, root.p.mprisPlayers, root.p.displayAudioStreams, AudioI18n)
              font.bold: !root.isRec && Model.streamRepresentsPlayer(row.node, root.p.activeMediaPlayer, root.p.mprisPlayers, root.p.displayAudioStreams)
              elide: Text.ElideRight
            }
            SecText {
              id: chevron
              visible: row.routeMenuAvailable
              Layout.preferredWidth: Style.space(22)
              text: row.pos === "top" ? "󰅀" : row.pos === "bottom" ? "󰅃"
                : ((row.pos !== "right") !== chevron.LayoutMirroring.enabled ? "󰅂" : "󰅁")
              color: row.curRoute && row.curRoute.mode === "override"
                ? Style.selectedStateColor(root.bar.foreground, Commons.Color.accent) : Qt.darker(root.bar.foreground, 1.2)
              horizontalAlignment: Text.AlignHCenter
            }
            Item { Layout.fillWidth: true }
          }
          AudioDropdown {
            id: routeDropdown
            invisibleTrigger: true
            anchors.fill: parent
            anchors.leftMargin: muteIcon.width
            visible: row.routeMenuAvailable
            popupDirection: ({ top: "down", bottom: "up", right: "left" })[row.pos] || "right"
            popupOffsetX: popupDirection === "down" || popupDirection === "up" ? -Style.space(6) - muteIcon.width : 0
            popupWidth: row.width
            value: row.curRoute && row.curRoute.mode && row.curRoute.target ? row.curRoute.mode + ":" + row.curRoute.target : ""
            options: row.routeOpts
            enabled: root.p.streamSerial(row.node) !== "" && !root.p.routeMutationBusy && !root.p.directDeviceMutationBusy
            foreground: root.bar.foreground
            fontFamily: root.bar.fontFamily
            onHovered: on => { if (on) root.p.claimCursor(root.mode, row.index) }
            onChanged: route => root.p.setStreamRoute(row.node, route, root.isRec ? "recording" : "playback")
            onPopupOpenChanged: row.reportPopup(popupOpen)
          }
        }
        RowLayout {
          width: parent.width
          spacing: Style.space(4)
          LevelSlider {
            id: sSlider
            maximum: row.volMax
            value: row.volume
            opacity: row.muted ? 0.5 : 1
            enabled: row.ready && !root.p.directDeviceMutationBusy
            meterEnabled: true
            meterLevel: row.meterLevel / Math.max(0.0001, row.volMax)
            onLevelChanged: v => { if (!root.p.directDeviceMutationBusy && row.ready) root.p.setAudioNodeVolume(row.node, v, row.volMax) }
            onRightClicked: if (!root.p.directDeviceMutationBusy && row.ready) root.p.toggleAudioNodeMute(row.node)
          }
          PctLabel {
            text: AudioI18n.tf("common.percent", AudioI18n.formatNumber(Math.round((sSlider.dragging ? sSlider.liveValue : row.volume) * 100)))
            opacity: row.muted ? 0.5 : 1
          }
        }
      }
      HoverHandler { onHoveredChanged: if (hovered) root.p.claimCursor(root.mode, row.index) }
    }
  }
}
