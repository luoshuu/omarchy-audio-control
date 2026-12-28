import QtQuick
import QtQuick.Controls as QQC
import QtQuick.Layouts
import qs.Ui
import qs.Ui as Ui
import qs.Commons
import qs.Commons as Commons
import "../core"

Item {
  id: root
  property string label: ""
  property string value: ""
  property var options: []
  property bool multiple: false
  property var values: []
  property string triggerLabel: AudioI18n.t("dropdown.chooseOption", "Choose an option")
  property string emptyText: AudioI18n.t("dropdown.noOptions", "No options available")
  property color foreground: Commons.Color.popups.text
  property string fontFamily: Style.font.family
  property string popupDirection: "down"
  property int popupWidth: 0
  property int popupOffsetX: 0
  property bool invisibleTrigger: false
  property bool hasCursor: false
  readonly property bool popupOpen: menu.visible
  readonly property bool searchable: options.length > 8
  readonly property int rowH: Style.space(34)
  signal changed(string value)
  signal selectionChanged(var values)
  signal hovered(bool isHovered)

  implicitWidth: Style.spacing.dropdownWidth
  implicitHeight: content.implicitHeight
  opacity: invisibleTrigger || enabled ? 1 : 0.6
  onEnabledChanged: if (!enabled) close()
  onVisibleChanged: if (!visible) close()

  component DropText: PlainText {
    foreground: root.foreground
    font.family: root.fontFamily
  }

  function open() { if (enabled && visible) menu.open() }
  function close() { menu.close() }
  function toggle() { return popupOpen ? close() : open() }
  function optVal(o) { return o && typeof o === "object" ? String(o.value) : String(o) }
  function optLabel(o) { return o && typeof o === "object" ? String(o.label ?? o.value) : String(o) }
  function isSelected(o) { return multiple ? values.includes(optVal(o)) : optVal(o) === value }
  function currentLabel() {
    if (multiple && values.length !== 1) {
      if (values.length <= 1) return ""
      return typeof AudioI18n !== "undefined"
        ? AudioI18n.tnf("dropdown.selectedCount", values.length, AudioI18n.formatNumber(values.length))
        : values.length + " selected"
    }
    let key = multiple ? values[0] : value
    let opt = options.find(e => optVal(e) === key)
    return opt === undefined ? key : optLabel(opt)
  }
  function commit(option) {
    if (option === null || option === undefined) return
    let key = optVal(option)
    if (!multiple) {
      menu.dismiss()
      return changed(key)
    }
    let next = values.slice()
    let idx = next.indexOf(key)
    if (idx >= 0) next.splice(idx, 1)
    else next.push(key)
    selectionChanged(next)
  }

  Column {
    id: content
    width: parent.width
    spacing: Style.spacing.labelGap
    DropText {
      visible: root.label !== ""
      width: parent.width
      text: root.label
      dim: 1.4
      font.pixelSize: Style.font.caption
      font.bold: true
      elide: Text.ElideRight
    }
    BorderSurface {
      id: trigger
      width: parent.width
      height: root.invisibleTrigger ? root.height : Style.spacing.controlHeight
      radius: Style.cornerRadius
      readonly property bool focused: activeFocus || root.popupOpen
      readonly property bool hot: trigMouse.containsMouse || root.hasCursor
      color: root.invisibleTrigger ? "transparent" : Style.controlFill(focused, hot, root.foreground, Commons.Color.accent)
      borderSpec: root.invisibleTrigger ? Border.none()
        : Border.controlSpec(focused ? "focus" : (hot ? "hover-cursor" : "normal"), root.foreground, Commons.Color.accent)
      Accessible.role: Accessible.ComboBox
      Accessible.name: root.label || triggerLabel.cur || root.triggerLabel
      Accessible.onPressAction: root.toggle()
      Keys.onPressed: e => {
        if (![Qt.Key_Return, Qt.Key_Enter, Qt.Key_Space, Qt.Key_Down].includes(e.key)) return
        root.toggle()
        e.accepted = true
      }
      RowLayout {
        visible: !root.invisibleTrigger
        anchors.fill: parent
        anchors.leftMargin: trigger.borderLeft + Style.spacing.controlPaddingX
        anchors.rightMargin: trigger.borderRight + Style.spacing.controlGap
        spacing: Style.spacing.controlGap
        DropText {
          id: triggerLabel
          readonly property string cur: root.currentLabel()
          Layout.fillWidth: true
          text: cur || root.triggerLabel
          dim: cur ? 1 : 1.4
          elide: Text.ElideRight
        }
        DropText {
          text: root.popupOpen ? "󰅃" : "󰅀"
          color: root.popupOpen ? Commons.Color.accent : Qt.darker(root.foreground, 1.25)
        }
      }
      PanelToolTip {
        visible: !root.invisibleTrigger && trigMouse.containsMouse && triggerLabel.truncated && !root.popupOpen
        text: triggerLabel.text
      }
      MouseArea {
        id: trigMouse
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onContainsMouseChanged: root.hovered(containsMouse)
        onClicked: {
          trigger.forceActiveFocus()
          root.toggle()
        }
      }
      QQC.Popup {
        id: menu
        objectName: "audioDropdownPopup"
        popupType: QQC.Popup.Item
        focus: true
        closePolicy: QQC.Popup.CloseOnEscape | QQC.Popup.CloseOnPressOutsideParent
        padding: Style.space(6)
        property point anchor: Qt.point(0, 0)
        property Item prevFocus: null
        readonly property Item win: trigger.Window.window ? trigger.Window.window.contentItem : null
        readonly property real searchH: root.searchable ? Style.space(44) : 0
        readonly property var geom: {
          let edge = Style.space(8)
          let gap = Style.space(4)
          let pad = topPadding + bottomPadding
          let w = Math.max(root.popupWidth || trigger.width, Style.space(300))
          if (win) w = Math.min(w, Math.max(0, win.width - edge * 2))
          let prefH = Math.max(1, Math.min(root.options.length, 8)) * root.rowH + searchH + pad
          let spA = anchor.y - gap - edge
          let spB = win ? win.height - anchor.y - trigger.height - gap - edge : prefH
          let canL = anchor.x >= w + gap + edge
          let canR = win && win.width - anchor.x - trigger.width >= w + gap + edge
          let side = root.popupDirection === "left" ? (canL ? -1 : (canR ? 1 : 0))
            : root.popupDirection === "right" ? (canR ? 1 : (canL ? -1 : 0)) : 0
          let above = root.popupDirection === "up" ? spA >= prefH || spA >= spB : spB < prefH && spA > spB
          let h = Math.min(prefH, win ? Math.max(0, win.height - edge * 2) : prefH,
            side ? prefH : Math.max(searchH + root.rowH + pad, above ? spA : spB))
          let wx = side < 0 ? -w - gap : (side > 0 ? trigger.width + gap
            : (root.LayoutMirroring.enabled ? trigger.width - w - root.popupOffsetX : root.popupOffsetX))
          let wy = side ? (trigger.height - h) / 2 : (above ? -h - gap : trigger.height + gap)
          return {
            w, h,
            x: win ? Math.max(edge - anchor.x, Math.min(wx, win.width - edge - w - anchor.x)) : wx,
            y: win ? Math.max(edge - anchor.y, Math.min(wy, win.height - edge - h - anchor.y)) : wy
          }
        }
        width: geom.w
        height: geom.h
        x: geom.x
        y: geom.y
        background: BorderSurface {
          color: Commons.Color.popups.background
          borderSpec: Border.surfaceSpec("popups", "border", Commons.Color.popups.border, Style.normalBorderWidth)
          radius: Style.cornerRadius
        }
        enter: Transition {
          NumberAnimation {
            property: "opacity"
            from: 0
            to: 1
            duration: Style.duration(100)
            easing.type: Easing.OutCubic
          }
        }
        function place() {
          let next = win ? trigger.mapToItem(win, 0, 0) : anchor
          if (next.x !== anchor.x || next.y !== anchor.y) anchor = next
        }
        function dismiss() {
          close()
          let t = prevFocus || trigger
          if (t.visible && t.enabled) t.forceActiveFocus()
        }
        function move(step) {
          list.currentIndex = list.count <= 0 ? -1 : Math.max(0, Math.min(list.count - 1, list.currentIndex + step))
        }
        onAboutToShow: {
          prevFocus = trigger.Window.window ? trigger.Window.window.activeFocusItem : null
          place()
          search.clear()
          list.restoreSelection()
        }
        onOpened: {
          if (!search.activeFocus && !list.activeFocus) (root.searchable ? search : list).forceActiveFocus()
          if (list.currentIndex >= 0) list.positionViewAtIndex(list.currentIndex, ListView.Contain)
        }
        Timer {
          interval: 50
          repeat: true
          running: menu.visible
          onTriggered: menu.place()
        }
        contentItem: Item {
          id: menuContent
          Ui.TextField {
            id: search
            objectName: "audioDropdownSearch"
            visible: root.searchable
            width: parent.width
            height: root.searchable ? menu.searchH - Style.space(4) : 0
            placeholderText: AudioI18n.t("dropdown.search", "Search")
            Accessible.name: placeholderText
            foreground: root.foreground
            font.family: root.fontFamily
            leftPadding: menuContent.LayoutMirroring.enabled && text !== "" ? clearSearch.width + Style.space(8) : horizontalPadding
            rightPadding: !menuContent.LayoutMirroring.enabled && text !== "" ? clearSearch.width + Style.space(8) : horizontalPadding
            Keys.onEscapePressed: menu.dismiss()
            Keys.onDownPressed: {
              if (list.count <= 0) return
              if (list.currentIndex < 0) menu.move(1)
              list.kbNav = true
              list.forceActiveFocus()
            }
            onAccepted: if (list.currentIndex >= 0 && list.currentIndex < list.count) root.commit(list.model[list.currentIndex])
          }
          AudioIconButton {
            id: clearSearch
            anchors.right: search.right
            anchors.rightMargin: Style.space(3)
            anchors.verticalCenter: search.verticalCenter
            visible: search.visible && search.text !== ""
            iconText: "󰅖"
            tooltipText: AudioI18n.t("dropdown.clearSearch", "Clear search")
            foreground: root.foreground
            onClicked: {
              search.clear()
              search.forceActiveFocus()
            }
          }
          DropText {
            visible: list.count === 0
            anchors.centerIn: list
            text: search.text === "" ? root.emptyText : AudioI18n.t("dropdown.noMatches", "No matches")
            dim: 1.35
          }
          ListView {
            id: list
            objectName: "audioDropdownOptions"
            anchors.fill: parent
            anchors.topMargin: menu.searchH
            clip: true
            boundsBehavior: Flickable.StopAtBounds
            keyNavigationEnabled: false
            readonly property bool overflows: count * root.rowH > height
            readonly property real gutter: overflows ? scrollbar.width + Style.space(3) : 0
            readonly property real optionW: width - gutter
            readonly property real optionX: root.LayoutMirroring.enabled ? gutter : 0
            readonly property int hoveredIndex: listHover.hovered
              && listHover.point.position.x >= optionX && listHover.point.position.x < optionX + optionW
              ? indexAt(listHover.point.position.x + contentX, listHover.point.position.y + contentY) : -1
            property bool kbNav: false
            model: {
              let q = root.searchable ? search.text.trim().toLowerCase() : ""
              if (!q) return root.options
              let terms = q.split(/\s+/)
              return root.options.filter(o => terms.every(t => root.optLabel(o).toLowerCase().includes(t)))
            }
            function restoreSelection() {
              kbNav = false
              let sel = model.findIndex(o => root.isSelected(o))
              currentIndex = sel >= 0 || !search.text || count === 0 ? sel : 0
            }
            onModelChanged: restoreSelection()
            HoverHandler {
              id: listHover
              onHoveredChanged: if (hovered) list.kbNav = false
              onPointChanged: if (hovered) list.kbNav = false
            }
            QQC.ScrollBar.vertical: QQC.ScrollBar {
              id: scrollbar
              objectName: "audioDropdownScrollBar"
              visible: list.overflows
              policy: list.overflows ? QQC.ScrollBar.AlwaysOn : QQC.ScrollBar.AlwaysOff
              width: Style.space(8)
              contentItem: Rectangle {
                radius: width / 2
                color: Util.alpha(root.foreground, scrollbar.active ? 0.65 : 0.35)
              }
            }
            Keys.onPressed: e => {
              let k = e.key
              let page = Math.max(1, Math.floor(height / root.rowH))
              if (k === Qt.Key_Escape) menu.dismiss()
              else if (k === Qt.Key_Up || e.text === "k") {
                if (currentIndex <= 0 && root.searchable) search.forceActiveFocus()
                else menu.move(-1)
              } else if (k === Qt.Key_Down || e.text === "j") menu.move(1)
              else if (k === Qt.Key_Home || k === Qt.Key_End) { if (count > 0) currentIndex = k === Qt.Key_Home ? 0 : count - 1 }
              else if (k === Qt.Key_PageUp || k === Qt.Key_PageDown) menu.move(k === Qt.Key_PageUp ? -page : page)
              else if ([Qt.Key_Return, Qt.Key_Enter, Qt.Key_Space].includes(k)) {
                if (currentIndex >= 0 && currentIndex < count) root.commit(model[currentIndex])
              } else if (root.searchable && e.text === "/") search.forceActiveFocus()
              else return
              kbNav = true
              e.accepted = true
            }
            delegate: Rectangle {
              id: opt
              required property var modelData
              required property int index
              readonly property bool selected: root.isSelected(modelData)
              readonly property bool action: !!modelData && modelData.action === true
              readonly property bool hot: list.kbNav ? list.activeFocus && ListView.isCurrentItem : list.hoveredIndex === index
              x: list.optionX
              width: list.optionW
              height: root.rowH
              radius: Style.cornerRadius
              color: hot ? Style.hoverFillFor(root.foreground, Commons.Color.accent) : "transparent"
              border.width: hot ? Style.hoverBorderWidth : 0
              border.color: Style.hoverBorderFor(root.foreground, Commons.Color.accent)
              Accessible.role: root.multiple ? Accessible.CheckBox : Accessible.ListItem
              Accessible.name: optText.text
              Accessible.checkable: root.multiple
              Accessible.checked: selected
              Accessible.selected: selected
              Accessible.onPressAction: root.commit(modelData)
              RowLayout {
                anchors.fill: parent
                anchors.leftMargin: Style.space(10)
                anchors.rightMargin: Style.space(8)
                spacing: Style.space(6)
                DropText {
                  id: optText
                  Layout.fillWidth: true
                  text: root.optLabel(opt.modelData)
                  color: opt.action ? Commons.Color.accent : root.foreground
                  font.bold: opt.selected
                  elide: Text.ElideRight
                }
                DropText {
                  Layout.preferredWidth: Style.space(16)
                  horizontalAlignment: Text.AlignHCenter
                  text: opt.selected ? "✓" : (root.multiple ? "□" : (opt.action ? "↵" : ""))
                  color: opt.selected ? Style.selectedStateColor(root.foreground, Commons.Color.accent)
                    : Qt.darker(root.foreground, 1.5)
                }
              }
              TapHandler {
                cursorShape: Qt.PointingHandCursor
                onTapped: {
                  list.currentIndex = opt.index
                  root.commit(opt.modelData)
                }
              }
              PanelToolTip {
                visible: hot && !list.kbNav && optText.truncated && !list.moving
                text: optText.text
              }
            }
          }
        }
      }
    }
  }
}
