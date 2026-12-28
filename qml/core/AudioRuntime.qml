import QtQuick
import "ReleasePaths.js" as ReleasePaths

QtObject {
  readonly property string scriptsDir: decodeURIComponent(
    String(Qt.resolvedUrl(ReleasePaths.root + "scripts/")).replace(/^file:\/\//, "")
  ).replace(/\/$/, "")
}
