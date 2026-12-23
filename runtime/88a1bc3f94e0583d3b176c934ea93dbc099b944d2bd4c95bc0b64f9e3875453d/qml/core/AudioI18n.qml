pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io
import "I18n.js" as I18n

// Self-contained plugin localization singleton. Watches Omarchy's language file
// and loads flat JSON catalogs from qml/i18n/ with regional -> base -> English
// fallback, re-evaluating bound UI text live without a shell restart.
QtObject {
  id: root

  readonly property string configHome: Quickshell.env("XDG_CONFIG_HOME") || (Quickshell.env("HOME") + "/.config")
  readonly property string languageFilePath: Quickshell.env("OMARCHY_LANGUAGE_FILE") || (configHome + "/omarchy/language")
  readonly property string catalogDir: decodeURIComponent(
    String(Qt.resolvedUrl("../i18n/")).replace(/^file:\/\//, "")
  ).replace(/\/+$/, "")

  readonly property string language: I18n.languageCode(languageFile.text())
  readonly property string baseLanguage: I18n.baseLanguage(language)
  readonly property var localeSettings: I18n.localeSettings(language)
  readonly property string formatLocale: localeSettings.formatLocale
  readonly property string decimal: localeSettings.decimal
  readonly property string zeroDigit: localeSettings.zeroDigit
  readonly property bool rightToLeft: localeSettings.direction === "rtl"

  readonly property string englishCatalogPath: catalogDir !== "" ? catalogDir + "/en.json" : ""
  readonly property string baseCatalogPath: catalogDir !== "" && baseLanguage !== language && baseLanguage !== "en"
    ? catalogDir + "/" + baseLanguage + ".json" : ""
  readonly property string languageCatalogPath: catalogDir !== "" && language !== "en"
    ? catalogDir + "/" + language + ".json" : ""

  readonly property var englishStrings: englishCatalogPath !== "" ? I18n.parseCatalog(englishFile.text()) : ({})
  readonly property var baseStrings: baseCatalogPath !== "" ? I18n.parseCatalog(baseFile.text()) : ({})
  readonly property var languageStrings: languageCatalogPath !== "" ? I18n.parseCatalog(languageCatalogFile.text()) : ({})
  readonly property var strings: I18n.mergeCatalogs(englishStrings, baseStrings, languageStrings)

  function t(key, fallback) {
    return I18n.lookupMerged(root.strings, key, fallback)
  }

  function tf(key) {
    var args = Array.prototype.slice.call(arguments, 1)
    return I18n.interpolate(t(key), args)
  }

  function tn(key, count, fallback) {
    return I18n.resolvePlural([
      [root.languageStrings, root.language],
      [root.baseStrings, root.baseLanguage],
      [root.englishStrings, "en"]
    ], key, count, fallback)
  }

  function tnf(key, count) {
    var args = Array.prototype.slice.call(arguments, 2)
    return I18n.interpolate(tn(key, count), args)
  }

  function formatNumber(value, decimals) {
    return I18n.formatNumberWith(value, decimals, root.decimal, root.zeroDigit)
  }

  property FileView languageFile: FileView {
    path: root.languageFilePath
    blockLoading: true
    blockAllReads: true
    watchChanges: true
    printErrors: false
    onFileChanged: reload()
  }

  property FileView englishFile: FileView {
    path: root.englishCatalogPath
    blockLoading: true
    blockAllReads: true
    watchChanges: true
    printErrors: false
    onFileChanged: reload()
  }

  property FileView baseFile: FileView {
    path: root.baseCatalogPath
    blockLoading: true
    blockAllReads: true
    watchChanges: true
    printErrors: false
    onFileChanged: reload()
  }

  property FileView languageCatalogFile: FileView {
    path: root.languageCatalogPath
    blockLoading: true
    blockAllReads: true
    watchChanges: true
    printErrors: false
    onFileChanged: reload()
  }
}
