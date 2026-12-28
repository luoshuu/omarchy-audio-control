#!/usr/bin/env node
'use strict'

const assert = require('node:assert/strict')
const cp = require('node:child_process')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const url = require('node:url')

const ROOT = path.resolve(__dirname, '..')
const I18N_DIR = path.join(ROOT, 'qml/i18n')
const I18n = require(path.join(ROOT, 'qml/core/I18n.js'))
const Model = require(path.join(ROOT, 'qml/core/Model.js'))

const EXPECTED_CATALOGS = [
  'ar', 'de', 'en', 'es', 'es-MX', 'fr', 'hi', 'it', 'ja', 'ko', 'pt', 'pt-BR', 'ru', 'zh-CN'
]

function extractPlaceholders(text) {
  return Array.from(new Set(String(text).match(/%[1-9]/g) || [])).sort()
}

function loadCatalog(code) {
  return JSON.parse(fs.readFileSync(path.join(I18N_DIR, code + '.json'), 'utf8'))
}

// ---------------------------------------------------------------------------
// 1. Validate every catalog in qml/i18n/*.json
// ---------------------------------------------------------------------------

{
  const files = fs.readdirSync(I18N_DIR).filter(f => f.endsWith('.json'))
  assert.deepEqual(
    files.map(f => f.replace(/\.json$/, '')).sort(),
    EXPECTED_CATALOGS,
    'Expected all 14 language catalogs under qml/i18n/'
  )

  const en = loadCatalog('en')
  const enKeys = Object.keys(en).sort()
  assert(enKeys.length >= 250, `Expected full UI string catalog, got ${enKeys.length} keys`)

  for (const code of EXPECTED_CATALOGS) {
    const raw = fs.readFileSync(path.join(I18N_DIR, code + '.json'), 'utf8')
    const catalog = JSON.parse(raw)
    assert.deepEqual(I18n.parseCatalog(raw), catalog, `Rejected ${code}.json`)
    assert(catalog && typeof catalog === 'object' && !Array.isArray(catalog), `${code}.json must be a JSON object`)

    const keys = Object.keys(catalog).sort()
    assert.deepEqual(keys, enKeys, `${code}.json key set differs from en.json`)

    const requiredPluralCats = I18n.pluralCategories(code).slice().sort()

    for (const key of enKeys) {
      const enVal = en[key]
      const val = catalog[key]

      if (typeof enVal === 'object') {
        assert(val && typeof val === 'object' && !Array.isArray(val), `${code}.json:${key} must be a plural object`)
        assert.deepEqual(
          Object.keys(val).sort(),
          requiredPluralCats,
          `${code}.json:${key} must provide exact CLDR plural categories ${JSON.stringify(requiredPluralCats)}`
        )
        const expectedPh = extractPlaceholders(enVal.other)
        for (const [cat, str] of Object.entries(val)) {
          assert(typeof str === 'string' && str.trim().length > 0, `${code}.json:${key}.${cat} must be non-empty`)
          assert.deepEqual(
            extractPlaceholders(str),
            expectedPh,
            `${code}.json:${key}.${cat} placeholder mismatch`
          )
        }
      } else {
        assert(typeof val === 'string' && val.trim().length > 0, `${code}.json:${key} must be a non-empty string`)
        assert.deepEqual(
          extractPlaceholders(val),
          extractPlaceholders(enVal),
          `${code}.json:${key} placeholder mismatch`
        )
        // Guard against accidentally leaving multi-word English sentences untranslated.
        if (code !== 'en' && enVal.includes(' ') && !/^(?:[LR] %1|%1 (?:Hz|kHz · %2)|PipeWire %1 · WirePlumber %2|%1 · %2|codec %1)$/.test(enVal)) {
          assert.notEqual(val, enVal, `${code}.json:${key} appears untranslated: ${val}`)
        }
      }
    }
  }
  console.log(`PASS: ${EXPECTED_CATALOGS.length} catalogs validated (${enKeys.length} keys each, exact CLDR plurals & placeholders)`)
}

// ---------------------------------------------------------------------------
// 2. Verify every key in en.json is used in qml/ and no QML key is missing
// ---------------------------------------------------------------------------

{
  const en = loadCatalog('en')
  const enKeys = new Set(Object.keys(en))
  const used = new Set()

  function walk(dir) {
    const out = []
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name)
      if (entry.isDirectory()) out.push(...walk(full))
      else if (entry.name.endsWith('.qml') || entry.name.endsWith('.js')) out.push(full)
    }
    return out
  }

  for (const file of walk(path.join(ROOT, 'qml'))) {
    if (file.endsWith('I18n.js') || file.endsWith('AudioI18n.qml')) continue
    const src = fs.readFileSync(file, 'utf8')
    for (const m of src.matchAll(/"([a-z][a-zA-Z0-9]*\.[a-zA-Z0-9_.]+)"/g)) {
      if (enKeys.has(m[1])) used.add(m[1])
    }
    for (const re of [
      /\b(?:AudioI18n|i18n)\.(?:t|tf|tn|tnf)\(\s*"([^"]+)"/g,
      /\btr\(\s*"([^"]+)"/g,
      /\btr(?:Text|Format|Plural)\([^,]+,\s*"([^"]+)"/g
    ]) {
      for (const m of src.matchAll(re)) {
        assert(enKeys.has(m[1]), `${path.relative(ROOT, file)} references missing i18n key: ${m[1]}`)
        used.add(m[1])
      }
    }
  }

  const unused = Array.from(enKeys).filter(k => !used.has(k)).sort()
  assert.deepEqual(unused, [], `Unused keys in en.json: ${unused.join(', ')}`)
  console.log(`PASS: 100% key coverage between qml/ and en.json (${used.size} keys)`)
}

// ---------------------------------------------------------------------------
// 3. Validate I18n.js language parsing, fallback chains, CLDR plurals,
//    number formatting, RTL flags, and single-pass interpolation
// ---------------------------------------------------------------------------

{
  assert.equal(I18n.languageCode(''), 'en')
  assert.equal(I18n.languageCode('  fr\nignored'), 'fr')
  assert.equal(I18n.languageCode('pt-BR\n'), 'pt-BR')
  assert.equal(I18n.languageCode('../etc/passwd'), 'en')
  assert.equal(I18n.languageCode('en_US.UTF-8'), 'en')
  assert.equal(I18n.baseLanguage('pt-BR'), 'pt')
  assert.equal(I18n.baseLanguage('es-ES'), 'es')
  assert.equal(I18n.baseLanguage('fr'), 'fr')
  for (const bad of ['', '[1]', '{', '{"k":null}', '{"k":{"one":"x"}}', '{"k":{"other":3}}'])
    assert.deepEqual(I18n.parseCatalog(bad), {})

  // RTL detection
  for (const rtl of ['ar', 'ar-AE', 'he', 'fa', 'ur']) assert.equal(I18n.isRightToLeft(rtl), true, rtl)
  for (const ltr of ['en', 'zh-CN', 'hi', 'es-MX', 'es', 'fr', 'pt-BR', 'pt', 'ru', 'de', 'ja', 'ko', 'it'])
    assert.equal(I18n.isRightToLeft(ltr), false, ltr)

  // Fallback resolution: regional -> base -> en -> fallback -> key
  const en = loadCatalog('en')
  const pt = loadCatalog('pt')
  const ptBR = loadCatalog('pt-BR')
  const es = loadCatalog('es')

  const ptBRPartial = { 'app.title': ptBR['app.title'] }
  const mergedPtBR = I18n.mergeCatalogs(en, pt, ptBRPartial)
  assert.equal(I18n.lookupMerged(mergedPtBR, 'app.title'), ptBR['app.title'], 'regional override wins')
  assert.equal(I18n.lookupMerged(mergedPtBR, 'common.reset'), pt['common.reset'], 'missing regional falls back to pt base')
  const ptMissingKey = Object.assign({}, pt)
  delete ptMissingKey['tabs.scenes']
  const mergedWithEnFallback = I18n.mergeCatalogs(en, ptMissingKey, ptBRPartial)
  assert.equal(I18n.lookupMerged(mergedWithEnFallback, 'tabs.scenes'), en['tabs.scenes'], 'missing base falls back to en')

  // es-ES (no regional catalog) -> es.json -> en.json
  const mergedEsES = I18n.mergeCatalogs(en, es, {})
  assert.equal(I18n.lookupMerged(mergedEsES, 'app.title'), es['app.title'])
  assert.equal(I18n.lookupMerged(mergedEsES, 'nonexistent.key', 'Fallback'), 'Fallback')
  assert.equal(I18n.lookupMerged(mergedEsES, 'nonexistent.key'), 'nonexistent.key')

  // Unknown language code -> en.json
  const mergedUnknown = I18n.mergeCatalogs(en, {}, {})
  assert.equal(I18n.lookupMerged(mergedUnknown, 'app.title'), en['app.title'])

  // Prototype-pollution immunity in mergeCatalogs / lookupMerged
  const polluted = I18n.mergeCatalogs(en, {}, JSON.parse('{"__proto__":{"pwn":"yes"},"constructor":"bad"}'))
  assert.equal(I18n.lookupMerged(polluted, 'pwn', 'safe'), 'safe')
  assert.equal(I18n.lookupMerged(polluted, 'constructor', 'safe'), 'safe')

  // CLDR plural selection across edge counts
  const edgeCounts = [0, 1, 2, 3, 5, 11, 12, 21, 22, 25, 100, 101, 102, 111]
  assert.deepEqual(
    edgeCounts.map(n => I18n.pluralCategory('en', n)),
    ['other', 'one', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other']
  )
  assert.deepEqual(
    edgeCounts.map(n => I18n.pluralCategory('fr', n)),
    ['one', 'one', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other']
  )
  assert.equal(I18n.pluralCategory('fr', 1000000), 'many')
  assert.deepEqual(
    edgeCounts.map(n => I18n.pluralCategory('pt-BR', n)),
    ['one', 'one', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other']
  )
  assert.deepEqual(
    edgeCounts.map(n => I18n.pluralCategory('pt', n)),
    ['other', 'one', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other']
  )
  assert.deepEqual(
    edgeCounts.map(n => I18n.pluralCategory('hi', n)),
    ['one', 'one', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other', 'other']
  )
  assert.deepEqual(
    edgeCounts.map(n => I18n.pluralCategory('ru', n)),
    ['many', 'one', 'few', 'few', 'many', 'many', 'many', 'one', 'few', 'many', 'many', 'one', 'few', 'many']
  )
  assert.deepEqual(
    edgeCounts.map(n => I18n.pluralCategory('ar', n)),
    ['zero', 'one', 'two', 'few', 'few', 'many', 'many', 'many', 'many', 'many', 'other', 'other', 'other', 'many']
  )
  for (const eastAsian of ['zh-CN', 'ja', 'ko']) {
    assert.deepEqual(edgeCounts.map(n => I18n.pluralCategory(eastAsian, n)), edgeCounts.map(() => 'other'))
  }

  // Real catalog plural lookups for Russian and Arabic
  const ru = loadCatalog('ru')
  const ar = loadCatalog('ar')
  assert.equal(I18n.interpolate(I18n.pickPlural(ru['scene.summary.devices'], 'ru', 1), ['1']), '1 устройство')
  assert.equal(I18n.interpolate(I18n.pickPlural(ru['scene.summary.devices'], 'ru', 2), ['2']), '2 устройства')
  assert.equal(I18n.interpolate(I18n.pickPlural(ru['scene.summary.devices'], 'ru', 5), ['5']), '5 устройств')
  assert.equal(I18n.interpolate(I18n.pickPlural(ru['scene.summary.devices'], 'ru', 11), ['11']), '11 устройств')
  assert.equal(I18n.interpolate(I18n.pickPlural(ru['scene.summary.devices'], 'ru', 21), ['21']), '21 устройство')
  assert.equal(I18n.interpolate(I18n.pickPlural(ar['scene.summary.devices'], 'ar', 0), ['0']), '0 أجهزة')
  assert.equal(I18n.interpolate(I18n.pickPlural(ar['scene.summary.devices'], 'ar', 1), ['1']), 'جهاز واحد (1)')
  assert.equal(I18n.interpolate(I18n.pickPlural(ar['scene.summary.devices'], 'ar', 2), ['2']), 'جهازان (2)')
  assert.equal(I18n.interpolate(I18n.pickPlural(ar['scene.summary.devices'], 'ar', 5), ['5']), '5 أجهزة')
  assert.equal(I18n.interpolate(I18n.pickPlural(ar['scene.summary.devices'], 'ar', 11), ['11']), '11 جهازًا')
  assert.equal(I18n.interpolate(I18n.pickPlural(ar['scene.summary.devices'], 'ar', 100), ['100']), '100 جهاز')

  // Number formatting decimal separators (matching Omarchy locales.json)
  for (const commaLang of ['es', 'es-ES', 'fr', 'pt-BR', 'pt', 'ru', 'de', 'it']) {
    assert.equal(I18n.formatNumber(44.1, 1, commaLang), '44,1', `${commaLang} decimal comma`)
    assert.equal(I18n.formatNumber(5.33, 1, commaLang), '5,3', `${commaLang} rounded comma`)
  }
  for (const dotLang of ['en', 'zh-CN', 'hi', 'ar', 'ja', 'ko', 'es-MX']) {
    assert.equal(I18n.formatNumber(44.1, 1, dotLang), '44.1', `${dotLang} decimal point`)
    assert.equal(I18n.formatNumber(5.33, 1, dotLang), '5.3', `${dotLang} rounded point`)
  }

  // Single-pass interpolation prevents untrusted %2 / $& injection
  assert.equal(I18n.interpolate('PipeWire %1 · WirePlumber %2', ['1.2 %2 $&', '0.5']), 'PipeWire 1.2 %2 $& · WirePlumber 0.5')

  // Model.js helpers with and without translator object
  function makeTr(code) {
    const base = I18n.baseLanguage(code)
    const baseCat = base !== code && base !== 'en' && fs.existsSync(path.join(I18N_DIR, base + '.json')) ? loadCatalog(base) : {}
    const langCat = code !== 'en' && fs.existsSync(path.join(I18N_DIR, code + '.json')) ? loadCatalog(code) : {}
    const merged = I18n.mergeCatalogs(en, baseCat, langCat)
    return {
      t: (k, fb) => I18n.lookupMerged(merged, k, fb),
      tn: (k, n, fb) => I18n.resolvePlural([[langCat, code], [baseCat, base], [en, 'en']], k, n, fb),
      formatNumber: (v, d) => I18n.formatNumber(v, d, code)
    }
  }
  const jaTr = makeTr('ja')
  const ruTr = makeTr('ru')
  assert.equal(Model.outputVolumeName(1.3, false), 'Overdrive')
  assert.equal(Model.outputVolumeName(1.3, false, jaTr), 'オーバードライブ')
  assert.equal(Model.sceneSummary({ devices: [1, 2, 3], defaults: { output: 'a', input: 'b' } }), '3 devices · defaults')
  assert.equal(Model.sceneSummary({ devices: [1, 2, 3], defaults: { output: 'a', input: 'b' } }, ruTr), '3 устройства · по умолчанию')
  assert.equal(Model.sceneSummary({ devices: [1, 2, 3, 4, 5] }, ruTr), '5 устройств')
  const sink = { name: 'spk', nickname: 'Speakers $&', ready: true, properties: { 'object.serial': 7 } }
  assert.deepEqual(Model.streamOutputOptions([sink], sink, null, jaTr), [
    { value: 'default:7', label: '既定の出力に従う' },
    { value: 'override:7', label: '常に Speakers $& を使用' }
  ])
  assert.equal(
    Model.audioProfileLabel({ value: 'a2dp-aac', label: 'High Fidelity Playback (codec AAC)', sinks: 1, sources: 0 }, true, jaTr),
    '高音質（AAC、マイクなし）'
  )
  assert.equal(Model.nodeLabel(null, jaTr), '不明')
  assert.equal(Model.streamLabel(null, [], [], jaTr), 'ストリーム')
  assert.equal(Model.recordingStreamLabel(null, jaTr), '録音中のアプリ')

  console.log('PASS: I18n.js fallback chains, CLDR plurals, formatNumber, RTL, and Model.js bindings')
}

// ---------------------------------------------------------------------------
// 4. Live offscreen Quickshell check instantiating Panel.qml & AdvancedAudio.qml
//    under en, fr, ar (RTL), ja, ru, and es-ES (regional -> base fallback),
//    including live hot-switching without restarting Quickshell
// ---------------------------------------------------------------------------

{
  const shellDir = process.env.AUDIO_TEST_OMARCHY_SHELL || '/usr/share/omarchy/shell'
  const requireQml = process.env.AUDIO_REQUIRE_QML === '1'
  const hasShell = fs.existsSync(path.join(shellDir, 'Ui')) && fs.existsSync(path.join(shellDir, 'Commons'))
  const hasQuickshell = cp.spawnSync('which', ['quickshell'], { encoding: 'utf8' }).status === 0

  if (!hasShell || !hasQuickshell) {
    if (requireQml) {
      throw new Error(`AUDIO_REQUIRE_QML=1 but quickshell (${hasQuickshell}) or Omarchy shell (${shellDir}) is unavailable`)
    }
    console.log('SKIP: offscreen Quickshell i18n check (quickshell or Omarchy shell not present)')
  } else {
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'audio-i18n-qml-'))
    try {
      // Mirror Ui/ with an offscreen KeyboardPanel shim (no layer-shell backend in offscreen QPA)
      const uiDir = path.join(tmp, 'Ui')
      fs.mkdirSync(uiDir)
      for (const entry of fs.readdirSync(path.join(shellDir, 'Ui'))) {
        if (entry === 'KeyboardPanel.qml') continue
        fs.symlinkSync(path.join(shellDir, 'Ui', entry), path.join(uiDir, entry))
      }
      fs.writeFileSync(path.join(uiDir, 'KeyboardPanel.qml'), `
import QtQuick
import Quickshell
import qs.Commons
import qs.Commons as Commons
FloatingWindow {
  id: root
  required property Item anchorItem
  required property QtObject bar
  property var owner: null
  property int margin: Style.gapsOut
  property int padding: Style.spacing.popupPadding
  property int contentWidth: Style.space(280)
  property int contentHeight: Style.space(200)
  property var borderSpec: Border.surfaceSpec("popups", "border", Commons.Color.popups.border, Math.max(1, Style.space(2)))
  property bool centerOnBar: false
  property bool open: false
  property int gap: Style.gapsOut
  property Item focusTarget: null
  default property alias contentItem: holder.children
  function fittedContentWidth(w, cap) { return Math.round(cap > 0 ? Math.min(w, cap) : w) }
  function fittedContentHeight(h, cap) { return Math.round(cap > 0 ? Math.min(Math.max(40, h), cap) : Math.max(40, h)) }
  function close() { if (owner && owner.close) owner.close(); else open = false }
  visible: open
  implicitWidth: Math.max(contentWidth, 400)
  implicitHeight: 600
  Item { id: holder; anchors.fill: parent }
}
`)
      fs.symlinkSync(path.join(shellDir, 'Commons'), path.join(tmp, 'Commons'), 'dir')
      // Exercise catalog replacement without writing through a link into the checkout.
      fs.cpSync(path.join(ROOT, 'qml'), path.join(tmp, 'pluginQml'), { recursive: true })
      const langFile = path.join(tmp, 'language')
      fs.writeFileSync(langFile, 'en\n')

      const rootUrl = JSON.stringify(url.pathToFileURL(path.join(tmp, 'pluginQml')).href + '/')
      const qmlFixture = `
import QtQuick
import QtTest as Test
import Quickshell
import Quickshell.Io
import qs.Commons
import "./pluginQml/core"

ShellRoot {
  id: root
  property var service: null
  property var panel: null
  property var advanced: null
  property var advancedWindow: null
  property var advancedScope: null
  property var advancedHero: null
  property var advancedKeyCatcher: null
  property var panelHero: null
  property var panelKeyCatcher: null
  property var balanceRow: null
  property var balanceSlider: null
  property real balanceCommit: NaN
  property int step: 0
  property bool failed: false

  Test.TestCase { id: keyboard; name: "LocalizedBalanceKeys"; when: false; optional: true }

  QtObject {
    id: hostBar
    property var shell: hostShell
    property bool activeMonitor: true
    property bool vertical: false
    property string position: "top"
    property color foreground: "#ffffff"
    property color barForeground: "#ffffff"
    property color background: "#000000"
    property color urgent: "#ff5555"
    property color muted: "#888888"
    property string fontFamily: Style.font.family
    property var activePopout: null
    function requestPopout(k) { activePopout = k }
    function releasePopout(k) { if (activePopout === k) activePopout = null }
    function isBarWidgetOpen() { return false }
    function summonBarWidget() { return true }
    function hideBarWidget() { return true }
    function showTooltip() {}
    function hideTooltip() {}
  }
  QtObject {
    id: hostShell
    property var bar: hostBar
    property var appLibrary: null
    function serviceFor() { return root.service }
    function firstPartyServiceFor() { return null }
    function hide() {}
    function summon() {}
  }

  function fail(msg) {
    failed = true
    console.log("I18N_QML_FAILURE", msg)
    Qt.callLater(Qt.quit)
  }
  function check(cond, msg) {
    if (!cond) { fail(msg); return false }
    return true
  }
  function create(rel, props) {
    var comp = Qt.createComponent(${rootUrl} + rel)
    if (!check(comp.status === Component.Ready, rel + ": " + comp.errorString())) return null
    var obj = comp.createObject(root, props)
    if (!check(!!obj, "Could not create " + rel)) return null
    return obj
  }
  function descendants(item) {
    var found = [], pending = [item]
    while (pending.length) {
      var next = pending.pop()
      if (!next || found.indexOf(next) !== -1) continue
      found.push(next)
      var children = next.data || next.children || []
      for (var i = 0; i < children.length; i++) pending.push(children[i])
      if (next.contentItem) pending.push(next.contentItem)
    }
    return found
  }

  function checkBalanceKeys() {
    var ordinaryRow = descendants(advancedWindow).find(function(i) {
      return i.isAudioRow && i.visible && i.balanceMode !== true
    })
    advanced.activeRow = balanceRow
    if (!check(advancedKeyCatcher.activeFocus, "Advanced key catcher lacks focus")) return false
    if (!check(ordinaryRow && ordinaryRow.LayoutMirroring.enabled === AudioI18n.rightToLeft,
        "Balance selection changed mirroring on other rows")) return false
    if (!check(balanceRow.LayoutMirroring.enabled === AudioI18n.rightToLeft
        && !balanceSlider.LayoutMirroring.enabled, "Balance slider layout direction is incorrect")) return false
    balanceCommit = NaN
    keyboard.keyClick(Qt.Key_Left)
    if (!check(balanceCommit === -0.1, "Left key must favor the left channel: " + balanceCommit)) return false
    balanceCommit = NaN
    keyboard.keyClick(Qt.Key_Right)
    if (!check(balanceCommit === 0.1, "Right key must favor the right channel: " + balanceCommit)) return false
    advanced.activeRow = ordinaryRow
    return check(advancedKeyCatcher.LayoutMirroring.enabled === AudioI18n.rightToLeft,
      "Advanced key catcher mirroring did not resume after leaving balance")
  }

  Component.onCompleted: {
    service = create("core/Service.qml", { backendPreparationCommand: ["/bin/false"] })
    if (!service) return
    panel = create("panels/Panel.qml", { service: service, bar: hostBar })
    if (!panel) return
    advanced = create("panels/AdvancedAudio.qml", { service: service, shell: hostShell })
    if (!advanced) return
    var advItems = descendants(advanced)
    advancedWindow = advItems.find(function(i) { return i.title === "Advanced Audio Control" })
    if (!check(!!advancedWindow, "Advanced window missing")) return
    advancedScope = advItems.find(function(i) { return i.LayoutMirroring !== undefined && i.focus === true })
    if (!check(!!advancedScope, "Advanced FocusScope missing")) return
    advancedHero = advItems.find(function(i) { return i.title === "Audio" && i.meta !== undefined })
    if (!check(!!advancedHero, "Advanced PanelHero missing")) return
    advancedKeyCatcher = advItems.find(function(i) { return i.blocked !== undefined && i.LayoutMirroring !== undefined })
    if (!check(!!advancedKeyCatcher, "Advanced PanelKeyCatcher missing")) return
    var panelItems = descendants(panel)
    panelHero = panelItems.find(function(i) { return i.title === "Audio" && i.meta !== undefined })
    if (!check(!!panelHero, "Panel PanelHero missing")) return
    panelKeyCatcher = panelItems.find(function(i) { return i.blocked !== undefined && i.LayoutMirroring !== undefined })
    if (!check(!!panelKeyCatcher, "Panel PanelKeyCatcher missing")) return
    balanceRow = advItems.find(function(i) { return i.balanceMode === true })
    if (!check(!!balanceRow, "Advanced balance row missing")) return
    balanceSlider = descendants(balanceRow).find(function(i) { return i.minimum === -1 })
    if (!check(!!balanceSlider, "Advanced balance slider missing")) return
    // Enable the real row without requiring a live stereo PipeWire device.
    advancedWindow.visible = true
    for (var item = balanceRow; item; item = item.parent) {
      if (!item.visible) item.visible = true
    }
    balanceRow.enabled = true
    balanceRow.value = 0
    balanceRow.committed.connect(function(value) { root.balanceCommit = value })
    advanced.focusCatcher()
  }

  Process { id: writer }

  function setLang(code) {
    writer.command = ["/bin/sh", "-c", "printf '%s\\n' '" + code + "' > " + ${JSON.stringify("'" + langFile.replace(/'/g, "'\\''") + "'")}]
    writer.running = true
  }

  Timer {
    interval: 180
    running: !root.failed
    repeat: true
    onTriggered: {
      if (!root.check(root.advancedWindow.title === "Advanced Audio Control",
          "Hyprland window title changed in " + AudioI18n.language)) return
      if (!root.check(root.advancedHero.title === root.panelHero.title,
          "Advanced heading did not localize in " + AudioI18n.language)) return
      if (root.step === 0) {
        if (!root.check(AudioI18n.language === "en", "Expected en, got " + AudioI18n.language)) return
        if (!root.check(AudioI18n.rightToLeft === false, "en must be LTR")) return
        if (!root.check(root.panelHero.title === "Audio", "en panel title: " + root.panelHero.title)) return
        if (!root.check(root.panelHero.meta === "Output unavailable", "en panel meta: " + root.panelHero.meta)) return
        if (!root.check(root.advanced.tabSpecs[0].label === "Devices", "en tab 0: " + root.advanced.tabSpecs[0].label)) return
        if (!root.checkBalanceKeys()) return
        root.setLang("fr")
      } else if (root.step === 1) {
        if (!root.check(AudioI18n.language === "fr", "Expected fr, got " + AudioI18n.language)) return
        if (!root.check(AudioI18n.rightToLeft === false, "fr must be LTR")) return
        if (!root.check(AudioI18n.formatNumber(44.1, 1) === "44,1", "fr decimal: " + AudioI18n.formatNumber(44.1, 1))) return
        if (!root.check(root.panelHero.meta === "Sortie indisponible", "fr panel meta: " + root.panelHero.meta)) return
        if (!root.check(root.advanced.tabSpecs[0].label === "Périphériques", "fr tab 0: " + root.advanced.tabSpecs[0].label)) return
        root.setLang("ar")
      } else if (root.step === 2) {
        if (!root.check(AudioI18n.language === "ar", "Expected ar, got " + AudioI18n.language)) return
        if (!root.check(AudioI18n.rightToLeft === true, "ar must be RTL")) return
        if (!root.check(root.advancedScope.LayoutMirroring.enabled === true, "ar must enable Advanced LayoutMirroring")) return
        if (!root.check(root.panelKeyCatcher.LayoutMirroring.enabled === true, "ar must enable Panel LayoutMirroring")) return
        if (!root.check(root.panelHero.title === "الصوت", "ar panel title: " + root.panelHero.title)) return
        if (!root.check(root.panelHero.meta === "الإخراج غير متاح", "ar panel meta: " + root.panelHero.meta)) return
        if (!root.check(root.advanced.tabSpecs[0].label === "الأجهزة", "ar tab 0: " + root.advanced.tabSpecs[0].label)) return
        if (!root.checkBalanceKeys()) return
        root.setLang("ja")
      } else if (root.step === 3) {
        if (!root.check(AudioI18n.language === "ja", "Expected ja, got " + AudioI18n.language)) return
        if (!root.check(AudioI18n.rightToLeft === false, "ja must be LTR")) return
        if (!root.check(root.advancedScope.LayoutMirroring.enabled === false, "ja must disable Advanced LayoutMirroring")) return
        if (!root.check(root.panelKeyCatcher.LayoutMirroring.enabled === false, "ja must disable Panel LayoutMirroring")) return
        if (!root.check(root.panelHero.title === "オーディオ", "ja panel title: " + root.panelHero.title)) return
        if (!root.check(root.advanced.tabSpecs[0].label === "デバイス", "ja tab 0: " + root.advanced.tabSpecs[0].label)) return
        root.setLang("ru")
      } else if (root.step === 4) {
        if (!root.check(AudioI18n.language === "ru", "Expected ru, got " + AudioI18n.language)) return
        if (!root.check(AudioI18n.formatNumber(44.1, 1) === "44,1", "ru decimal: " + AudioI18n.formatNumber(44.1, 1))) return
        if (!root.check(root.panelHero.title === "Аудио", "ru panel title: " + root.panelHero.title)) return
        if (!root.check(AudioI18n.tnf("scene.summary.devices", 2, AudioI18n.formatNumber(2)) === "2 устройства", "ru few plural")) return
        if (!root.check(AudioI18n.tnf("scene.summary.devices", 5, AudioI18n.formatNumber(5)) === "5 устройств", "ru many plural")) return
        root.setLang("es-ES")
      } else if (root.step === 5) {
        if (!root.check(AudioI18n.language === "es-ES", "Expected es-ES, got " + AudioI18n.language)) return
        if (!root.check(AudioI18n.formatNumber(44.1, 1) === "44,1", "es-ES decimal: " + AudioI18n.formatNumber(44.1, 1))) return
        if (!root.check(root.advanced.tabSpecs[0].label === "Dispositivos", "es-ES tab 0: " + root.advanced.tabSpecs[0].label)) return
        root.setLang("zh-CN")
      } else if (root.step === 6) {
        if (!root.check(AudioI18n.language === "zh-CN", "Expected zh-CN, got " + AudioI18n.language)) return
        if (!root.check(root.panel.recordingTooltip === "输出不可用", "zh-CN tooltip: " + root.panel.recordingTooltip)) return
        root.setLang("pt-BR")
      } else if (root.step === 7) {
        if (!root.check(AudioI18n.language === "pt-BR", "Expected pt-BR, got " + AudioI18n.language)) return
        if (!root.check(AudioI18n.formatNumber(44.1, 1) === "44,1", "pt-BR decimal: " + AudioI18n.formatNumber(44.1, 1))) return
        root.setLang("en")
      } else if (root.step === 8) {
        writer.command = ["mv", AudioI18n.englishCatalogPath, AudioI18n.englishCatalogPath + ".old"]
        writer.running = true
      } else if (root.step === 9) {
        if (!root.check(AudioI18n.tf("common.percent", "65") === "65%", "Lost percentage during catalog removal")) return
        writer.command = ["sh", "-c", "echo '{' > \\"$1\\"", "test", AudioI18n.englishCatalogPath]
        writer.running = true
      } else if (root.step === 10) {
        if (!root.check(AudioI18n.tf("common.percent", "65") === "65%", "Lost percentage on partial write")) return
        writer.command = ["sed", "-i", "s/%1%/%1 pct/g", AudioI18n.englishCatalogPath + ".old"]
        writer.running = true
      } else if (root.step === 11) {
        writer.command = ["mv", AudioI18n.englishCatalogPath + ".old", AudioI18n.englishCatalogPath]
        writer.running = true
      } else if (root.step === 12) {
        if (!root.check(AudioI18n.tf("common.percent", "65") === "65 pct", "Did not adopt replacement catalog")) return
        root.setLang("fr")
      } else if (root.step === 13) {
        writer.command = ["mv", AudioI18n.languageCatalogPath, AudioI18n.languageCatalogPath + ".old"]
        writer.running = true
      } else if (root.step === 14) {
        if (!root.check(root.panelHero.meta === "Sortie indisponible", "Lost French on catalog removal")) return
        root.setLang("da")
      } else if (root.step === 15) {
        if (!root.check(root.panelHero.meta === "Output unavailable", "Reused French for an unsupported language")) return
        console.log("I18N_QML_SUCCESS")
        Qt.quit()
      }
      root.step++
    }
  }
  Timer { interval: 6000; running: true; onTriggered: root.fail("Timed out waiting for live i18n checks") }
}
`
      const fixturePath = path.join(tmp, 'shell.qml')
      fs.writeFileSync(fixturePath, qmlFixture)

      const env = {
        PATH: process.env.PATH,
        LANG: 'en_US.UTF-8',
        HOME: tmp,
        XDG_RUNTIME_DIR: tmp,
        XDG_CONFIG_HOME: path.join(tmp, 'config'),
        XDG_STATE_HOME: path.join(tmp, 'state'),
        XDG_CACHE_HOME: path.join(tmp, 'cache'),
        PIPEWIRE_RUNTIME_DIR: tmp,
        PIPEWIRE_REMOTE: 'absent-i18n-test',
        PULSE_SERVER: 'unix:' + path.join(tmp, 'absent-pulse'),
        DBUS_SYSTEM_BUS_ADDRESS: 'unix:path=' + path.join(tmp, 'absent-bus'),
        QT_QPA_PLATFORM: 'offscreen',
        QT_QUICK_BACKEND: 'software',
        OMARCHY_LANGUAGE_FILE: langFile
      }
      const res = cp.spawnSync(
        'dbus-run-session',
        ['--', 'quickshell', '--no-color', '--path', fixturePath],
        { env, encoding: 'utf8', timeout: 15000 }
      )
      const output = (res.stdout || '') + (res.stderr || '')
      assert.equal(res.status, 0, `Quickshell i18n check exited ${res.status}:\n${output}`)
      assert(output.includes('I18N_QML_SUCCESS'), `Missing I18N_QML_SUCCESS:\n${output}`)
      for (const bad of ['I18N_QML_FAILURE', 'TypeError:', 'ReferenceError:', 'Binding loop']) {
        assert(!output.includes(bad), `Unexpected ${bad} in Quickshell output:\n${output}`)
      }
      console.log('PASS: live language switching, catalog removal and recovery, stable Hyprland title, physical balance keys in LTR and RTL')

      // Also verify cold startup directly in RTL Arabic (OMARCHY_LANGUAGE_FILE="ar" before launch).
      fs.writeFileSync(langFile, 'ar\n')
      const coldFixture = path.join(tmp, 'cold_ar.qml')
      fs.writeFileSync(coldFixture, `
import QtQuick
import Quickshell
import qs.Commons
import "./pluginQml/core"
ShellRoot {
  id: root
  property var service: null
  property var advanced: null
  Component.onCompleted: {
    var sc = Qt.createComponent(${rootUrl} + "core/Service.qml")
    service = sc.createObject(root, { backendPreparationCommand: ["/bin/false"] })
    var ac = Qt.createComponent(${rootUrl} + "panels/AdvancedAudio.qml")
    advanced = ac.createObject(root, { service: service, shell: null })
  }
  Timer {
    interval: 150; running: true
    onTriggered: {
      if (AudioI18n.language !== "ar" || !AudioI18n.rightToLeft || root.advanced.tabSpecs[0].label !== "الأجهزة") {
        console.log("I18N_QML_FAILURE cold_ar", AudioI18n.language, AudioI18n.rightToLeft, root.advanced.tabSpecs[0].label)
      } else {
        console.log("I18N_COLD_AR_SUCCESS")
      }
      Qt.quit()
    }
  }
}
`)
      const coldRes = cp.spawnSync(
        'dbus-run-session',
        ['--', 'quickshell', '--no-color', '--path', coldFixture],
        { env, encoding: 'utf8', timeout: 15000 }
      )
      const coldOut = (coldRes.stdout || '') + (coldRes.stderr || '')
      assert.equal(coldRes.status, 0, `Cold AR check exited ${coldRes.status}:\n${coldOut}`)
      assert(coldOut.includes('I18N_COLD_AR_SUCCESS'), `Missing I18N_COLD_AR_SUCCESS:\n${coldOut}`)
      for (const bad of ['I18N_QML_FAILURE', 'TypeError:', 'ReferenceError:', 'Binding loop']) {
        assert(!coldOut.includes(bad), `Unexpected ${bad} in cold AR output:\n${coldOut}`)
      }
      console.log('PASS: cold startup directly in RTL Arabic (ar) with zero errors')
    } finally {
      fs.rmSync(tmp, { recursive: true, force: true })
    }
  }
}
