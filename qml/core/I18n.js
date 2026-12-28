// Self-contained localization helpers shared by AudioI18n.qml and Node tests.
// Matches Omarchy's language codes, CLDR cardinal plural rules, and locale
// number formatting without depending on qs.Commons.I18n.

var PLURAL_ORDER = ["zero", "one", "two", "few", "many", "other"]

var RTL_LANGUAGES = { ar: true, fa: true, he: true, ur: true }

// Decimal separators, zero digits, and directions matching Omarchy's
// default/i18n/locales.json (plus base "es" for European/generic Spanish).
var LOCALE_SETTINGS = {
  en: { formatLocale: "en-US", decimal: ".", zeroDigit: "0", direction: "ltr" },
  "zh-CN": { formatLocale: "zh-CN", decimal: ".", zeroDigit: "0", direction: "ltr" },
  "zh-TW": { formatLocale: "zh-TW", decimal: ".", zeroDigit: "0", direction: "ltr" },
  zh: { formatLocale: "zh-CN", decimal: ".", zeroDigit: "0", direction: "ltr" },
  hi: { formatLocale: "hi-IN", decimal: ".", zeroDigit: "0", direction: "ltr" },
  "es-MX": { formatLocale: "es-MX", decimal: ".", zeroDigit: "0", direction: "ltr" },
  es: { formatLocale: "es-ES", decimal: ",", zeroDigit: "0", direction: "ltr" },
  fr: { formatLocale: "fr-FR", decimal: ",", zeroDigit: "0", direction: "ltr" },
  ar: { formatLocale: "ar-AE", decimal: ".", zeroDigit: "0", direction: "rtl" },
  "pt-BR": { formatLocale: "pt-BR", decimal: ",", zeroDigit: "0", direction: "ltr" },
  pt: { formatLocale: "pt-PT", decimal: ",", zeroDigit: "0", direction: "ltr" },
  ru: { formatLocale: "ru-RU", decimal: ",", zeroDigit: "0", direction: "ltr" },
  de: { formatLocale: "de-DE", decimal: ",", zeroDigit: "0", direction: "ltr" },
  ja: { formatLocale: "ja-JP", decimal: ".", zeroDigit: "0", direction: "ltr" },
  ko: { formatLocale: "ko-KR", decimal: ".", zeroDigit: "0", direction: "ltr" },
  it: { formatLocale: "it-IT", decimal: ",", zeroDigit: "0", direction: "ltr" },
  da: { formatLocale: "da-DK", decimal: ",", zeroDigit: "0", direction: "ltr" },
  fi: { formatLocale: "fi-FI", decimal: ",", zeroDigit: "0", direction: "ltr" },
  el: { formatLocale: "el-GR", decimal: ",", zeroDigit: "0", direction: "ltr" },
  hu: { formatLocale: "hu-HU", decimal: ",", zeroDigit: "0", direction: "ltr" },
  is: { formatLocale: "is-IS", decimal: ",", zeroDigit: "0", direction: "ltr" },
  fil: { formatLocale: "fil-PH", decimal: ".", zeroDigit: "0", direction: "ltr" },
  sv: { formatLocale: "sv-SE", decimal: ",", zeroDigit: "0", direction: "ltr" },
  tr: { formatLocale: "tr-TR", decimal: ",", zeroDigit: "0", direction: "ltr" },
  vi: { formatLocale: "vi-VN", decimal: ",", zeroDigit: "0", direction: "ltr" },
  ur: { formatLocale: "ur-PK", decimal: ".", zeroDigit: "0", direction: "rtl" },
  bn: { formatLocale: "bn-BD", decimal: ".", zeroDigit: "০", direction: "ltr" },
  ca: { formatLocale: "ca-AD", decimal: ",", zeroDigit: "0", direction: "ltr" },
  si: { formatLocale: "si-LK", decimal: ".", zeroDigit: "0", direction: "ltr" },
  ta: { formatLocale: "ta-LK", decimal: ".", zeroDigit: "0", direction: "ltr" },
  th: { formatLocale: "th-TH", decimal: ".", zeroDigit: "0", direction: "ltr" },
  uz: { formatLocale: "uz-UZ", decimal: ",", zeroDigit: "0", direction: "ltr" },
  pl: { formatLocale: "pl-PL", decimal: ",", zeroDigit: "0", direction: "ltr" },
  lt: { formatLocale: "lt-LT", decimal: ",", zeroDigit: "0", direction: "ltr" },
  ga: { formatLocale: "ga-IE", decimal: ".", zeroDigit: "0", direction: "ltr" },
  nl: { formatLocale: "nl-NL", decimal: ",", zeroDigit: "0", direction: "ltr" },
  no: { formatLocale: "nb-NO", decimal: ",", zeroDigit: "0", direction: "ltr" },
  id: { formatLocale: "id-ID", decimal: ",", zeroDigit: "0", direction: "ltr" },
  sw: { formatLocale: "sw-TZ", decimal: ".", zeroDigit: "0", direction: "ltr" },
  fa: { formatLocale: "fa-IR", decimal: "٫", zeroDigit: "۰", direction: "rtl" },
  ms: { formatLocale: "ms-MY", decimal: ".", zeroDigit: "0", direction: "ltr" },
  uk: { formatLocale: "uk-UA", decimal: ",", zeroDigit: "0", direction: "ltr" },
  ro: { formatLocale: "ro-RO", decimal: ",", zeroDigit: "0", direction: "ltr" },
  cs: { formatLocale: "cs-CZ", decimal: ",", zeroDigit: "0", direction: "ltr" },
  sr: { formatLocale: "sr-RS", decimal: ",", zeroDigit: "0", direction: "ltr" },
  he: { formatLocale: "he-IL", decimal: ".", zeroDigit: "0", direction: "rtl" },
  bg: { formatLocale: "bg-BG", decimal: ",", zeroDigit: "0", direction: "ltr" },
  sk: { formatLocale: "sk-SK", decimal: ",", zeroDigit: "0", direction: "ltr" },
  hr: { formatLocale: "hr-HR", decimal: ",", zeroDigit: "0", direction: "ltr" },
  sl: { formatLocale: "sl-SI", decimal: ",", zeroDigit: "0", direction: "ltr" },
  et: { formatLocale: "et-EE", decimal: ",", zeroDigit: "0", direction: "ltr" },
  lv: { formatLocale: "lv-LV", decimal: ",", zeroDigit: "0", direction: "ltr" }
}

function own(obj, key) {
  return !!obj && Object.prototype.hasOwnProperty.call(obj, key)
}

function within(value, low, high) {
  return value >= low && value <= high
}

function languageCode(raw) {
  var text = String(raw || "")
  var firstLine = text.split(/\r?\n/)[0] || ""
  var code = firstLine.trim()
  if (!/^[a-z]{2,3}(-[A-Za-z]{2})?$/.test(code)) return "en"
  return code
}

function baseLanguage(code) {
  return languageCode(code).split("-")[0]
}

function isRightToLeft(code) {
  var clean = languageCode(code)
  var base = clean.split("-")[0]
  return own(RTL_LANGUAGES, clean) || own(RTL_LANGUAGES, base)
}

function localeSettings(code) {
  var clean = languageCode(code)
  if (own(LOCALE_SETTINGS, clean)) return LOCALE_SETTINGS[clean]
  var base = clean.split("-")[0]
  if (own(LOCALE_SETTINGS, base)) return LOCALE_SETTINGS[base]
  return {
    formatLocale: "en-US",
    decimal: ".",
    zeroDigit: "0",
    direction: isRightToLeft(clean) ? "rtl" : "ltr"
  }
}

function parseCatalog(raw) {
  try {
    var parsed = JSON.parse(raw || "{}")
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return ({})
    // A replacement is published as a whole. A malformed entry must not
    // displace the previously loaded catalog while a file is being written.
    for (var key of Object.keys(parsed)) {
      if (key === "__proto__" || key === "constructor" || key === "prototype") return ({})
      var value = parsed[key]
      if (!isCatalogValue(value)) return ({})
      if (typeof value !== "string") {
        if (!own(value, "other")) return ({})
        for (var form of Object.keys(value))
          if (typeof value[form] !== "string" || !value[form]) return ({})
      }
    }
    return parsed
  } catch (e) {
    return ({})
  }
}

function isCatalogValue(value) {
  if (typeof value === "string") return value.length > 0
  return !!value && typeof value === "object" && !Array.isArray(value)
}

function mergeCatalogs(english, base, language) {
  var merged = Object.create(null)
  var layers = [english, base, language]
  for (var i = 0; i < layers.length; i++) {
    var layer = layers[i]
    if (!layer || typeof layer !== "object" || Array.isArray(layer)) continue
    var keys = Object.keys(layer)
    for (var j = 0; j < keys.length; j++) {
      var key = keys[j]
      if (key === "__proto__" || key === "constructor" || key === "prototype") continue
      if (isCatalogValue(layer[key])) merged[key] = layer[key]
    }
  }
  return merged
}

function pluralCategory(code, count) {
  var n = Math.abs(Math.trunc(Number(count) || 0))
  var n10 = n % 10
  var n100 = n % 100
  var millions = n !== 0 && n % 1000000 === 0
  var key = String(code || "")

  switch (key) {
  case "ja": case "ko": case "zh": case "zh-CN": case "zh-TW": case "th": case "vi": case "id": case "ms":
    return "other"
  case "hi": case "bn": case "fa": case "si":
    return n <= 1 ? "one" : "other"
  case "fr": case "pt-BR":
    return n <= 1 ? "one" : millions ? "many" : "other"
  case "ca": case "es": case "es-MX": case "it": case "pt":
    return n === 1 ? "one" : millions ? "many" : "other"
  case "fil":
    return (n10 === 4 || n10 === 6 || n10 === 9) ? "other" : "one"
  case "is":
    return n10 === 1 && n100 !== 11 ? "one" : "other"
  case "cs": case "sk":
    return n === 1 ? "one" : within(n, 2, 4) ? "few" : "other"
  case "pl":
    if (n === 1) return "one"
    return within(n10, 2, 4) && !within(n100, 12, 14) ? "few" : "many"
  case "ru": case "uk":
    if (n10 === 1 && n100 !== 11) return "one"
    return within(n10, 2, 4) && !within(n100, 12, 14) ? "few" : "many"
  case "hr": case "sr":
    if (n10 === 1 && n100 !== 11) return "one"
    return within(n10, 2, 4) && !within(n100, 12, 14) ? "few" : "other"
  case "sl":
    if (n100 === 1) return "one"
    if (n100 === 2) return "two"
    return within(n100, 3, 4) ? "few" : "other"
  case "lt":
    if (within(n100, 11, 19)) return "other"
    return n10 === 1 ? "one" : n10 >= 2 ? "few" : "other"
  case "lv":
    if (n10 === 0 || within(n100, 11, 19)) return "zero"
    return n10 === 1 ? "one" : "other"
  case "ro":
    if (n === 1) return "one"
    return n === 0 || within(n100, 1, 19) ? "few" : "other"
  case "ar":
    if (n <= 2) return ["zero", "one", "two"][n]
    return within(n100, 3, 10) ? "few" : within(n100, 11, 99) ? "many" : "other"
  case "he":
    return n === 1 ? "one" : n === 2 ? "two" : "other"
  case "ga":
    if (n <= 2) return n === 0 ? "other" : n === 1 ? "one" : "two"
    return within(n, 3, 6) ? "few" : within(n, 7, 10) ? "many" : "other"
  default:
    if (key.indexOf("-") !== -1) return pluralCategory(key.split("-")[0], count)
    return n === 1 ? "one" : "other"
  }
}

function pluralCategories(code) {
  var seen = { other: true }
  for (var n = 0; n <= 1000; n++) seen[pluralCategory(code, n)] = true
  seen[pluralCategory(code, 1000000)] = true
  return PLURAL_ORDER.filter(function(name) { return seen[name] })
}

function pickPlural(entry, code, count) {
  if (typeof entry === "string") return entry.length > 0 ? entry : undefined
  if (!entry || typeof entry !== "object" || Array.isArray(entry)) return undefined
  var cat = pluralCategory(code, count)
  if (own(entry, cat) && typeof entry[cat] === "string" && entry[cat].length > 0) return entry[cat]
  return own(entry, "other") && typeof entry.other === "string" && entry.other.length > 0 ? entry.other : undefined
}

function lookupMerged(strings, key, fallback) {
  var value = strings && own(strings, key) ? strings[key] : undefined
  if (value && typeof value === "object" && !Array.isArray(value)) {
    value = own(value, "other") ? value.other : undefined
  }
  if (typeof value === "string" && value.length > 0) return value
  return fallback !== undefined ? fallback : key
}

function resolveText(layers, key, fallback) {
  for (var i = 0; i < layers.length; i++) {
    var catalog = layers[i]
    if (!catalog || typeof catalog !== "object" || !own(catalog, key)) continue
    var value = catalog[key]
    if (value && typeof value === "object" && !Array.isArray(value)) {
      value = own(value, "other") ? value.other : undefined
    }
    if (typeof value === "string" && value.length > 0) return value
  }
  return fallback !== undefined ? fallback : key
}

function resolvePlural(layers, key, count, fallback) {
  for (var i = 0; i < layers.length; i++) {
    var pair = layers[i]
    var catalog = pair && pair[0]
    var code = pair && pair[1]
    if (!catalog || typeof catalog !== "object" || !own(catalog, key)) continue
    var value = pickPlural(catalog[key], code, count)
    if (typeof value === "string" && value.length > 0) return value
  }
  return fallback !== undefined ? fallback : key
}

function interpolate(template, args) {
  var text = String(template === undefined || template === null ? "" : template)
  if (!args || !args.length) return text
  return text.replace(/%([1-9])/g, function(match, indexText) {
    var index = Number(indexText) - 1
    return index >= 0 && index < args.length ? String(args[index]) : match
  })
}

function formatNumberWith(value, decimals, decimal, zeroDigit) {
  var number = Number(value)
  if (!isFinite(number)) return String(value)
  var text = decimals === undefined ? String(number) : number.toFixed(decimals)
  if (decimal && decimal !== ".") text = text.replace(".", decimal)
  if (zeroDigit && zeroDigit !== "0") {
    var zero = zeroDigit.charCodeAt(0)
    text = text.replace(/[0-9]/g, function(digit) {
      return String.fromCharCode(zero + digit.charCodeAt(0) - 48)
    })
  }
  return text
}

function formatNumber(value, decimals, code) {
  var settings = localeSettings(code)
  return formatNumberWith(value, decimals, settings.decimal, settings.zeroDigit)
}

if (typeof module !== "undefined") {
  module.exports = {
    PLURAL_ORDER: PLURAL_ORDER,
    LOCALE_SETTINGS: LOCALE_SETTINGS,
    languageCode: languageCode,
    baseLanguage: baseLanguage,
    isRightToLeft: isRightToLeft,
    localeSettings: localeSettings,
    parseCatalog: parseCatalog,
    mergeCatalogs: mergeCatalogs,
    pluralCategory: pluralCategory,
    pluralCategories: pluralCategories,
    pickPlural: pickPlural,
    lookupMerged: lookupMerged,
    resolveText: resolveText,
    resolvePlural: resolvePlural,
    interpolate: interpolate,
    formatNumberWith: formatNumberWith,
    formatNumber: formatNumber
  }
}
