import qs.Ui
import qs.Commons
import qs.Commons as Commons

PanelActionButton {
  property bool urgent: false
  size: Style.space(28)
  hoverColor: urgent ? Commons.Color.urgent : foreground
}
