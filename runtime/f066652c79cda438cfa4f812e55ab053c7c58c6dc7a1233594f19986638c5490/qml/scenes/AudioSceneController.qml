import QtQuick
import "../core"

Item {
  id: root
  property var service: null
  property bool busy: false
  property bool writing: false
  property bool destroying: false
  signal finished(string message, bool isError)
  Component.onDestruction: destroying = true

  function nextName(scenes) {
    let used = Object.create(null)
    for (let s of scenes) used[s.name] = true
    for (let n = 1; n < 100; n++) {
      let candidate = AudioI18n.tf("scene.defaultName", AudioI18n.formatNumber(n))
      if (!used[candidate]) return candidate
    }
    return AudioI18n.tf("scene.defaultName", AudioI18n.formatNumber(Math.floor(Math.random() * 100000)))
  }
  function apply(scene) {
    if (busy || !service || !service.ready) return
    busy = true
    service.call(root, "scene.apply", { scene }, (r, err) => {
      root.busy = false
      let name = err ? scene.name : r.name
      let failed = !!err || r.errors.length > 0
      let msg = failed ? AudioI18n.tf("scene.status.appliedPartial", name)
        : r.skipped.length > 0 ? AudioI18n.tf("scene.status.appliedSkipped", name, r.skipped.join(", "))
        : AudioI18n.tf("scene.status.applied", name)
      root.finished(msg, failed)
    })
  }
  function saveNew(scenes) {
    if (busy || writing || !service || !service.ready) return
    busy = true
    service.call(root, "scene.capture", { name: nextName(scenes) }, (scene, error) => {
      root.busy = false
      if (error) return root.finished(error.message, true)
      scene.savedAt = new Date().toISOString()
      root.writing = true
      root.service.call(root, "scenes.save", { name: scene.name, scene }, (_r, err) => {
        root.writing = false
        root.finished(err ? AudioI18n.tf("scene.status.saveFailed", scene.name)
          : AudioI18n.tf("scene.status.saved", scene.name), !!err)
      })
    })
  }
  function remove(scene) {
    if (!scene || busy || writing || !service || !service.ready) return
    writing = true
    service.call(root, "scenes.delete", { name: scene.name }, (_r, err) => {
      root.writing = false
      if (err) root.finished(AudioI18n.t("scene.status.deleteFailed", "Could not delete the scene"), true)
    })
  }
}
