// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd
    property string removed
    property var restored: null
    property int removedItem: 0
    property int emptied: -1
    property string failedKind: ""
    property var tooBig: []

    readonly property string docs: "lautta://user-documents/"

    SearchTestSupport { id: support }
    TrashModel { id: trash }

    Instantiator {
        id: rows
        model: trash
        delegate: QtObject {
            readonly property string title: name
            readonly property int key: trashId
        }
    }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond) {
        return Wait.until(support.spin, cond, 30)
    }

    function keyOf(title) {
        for (var i = 0; i < rows.count; ++i) {
            if (rows.objectAt(i).title === title)
                return rows.objectAt(i).key
        }
        return 0
    }

    function trashAll(names) {
        var uris = JSON.stringify(names.map(function (n) { return root.docs + n }))
        root.removed = ""
        Operations.remove(uris)
        check(until(function () { return root.removed === uris }), "deleted to the Trash: " + names)
        trash.reload()
        check(until(function () { return names.every(function (n) { return keyOf(n) > 0 }) }), "the Trash lists " + names)
    }

    Component.onCompleted: {
        Operations.removed.connect(function (uris) { root.removed = uris })
        Operations.trashFull.connect(function (uris) { root.tooBig.push(uris) })
        trash.restored.connect(function (id, uri) { root.restored = { "id": id, "uri": uri } })
        trash.removedItem.connect(function (id) { root.removedItem = id })
        trash.emptied.connect(function (count) { root.emptied = count })
        trash.failed.connect(function (kind) { root.failedKind = kind })
        check(support.write("Documents/back.txt", "b", 0) && support.write("Documents/gone.txt", "g", 0)
              && support.write("Documents/last.txt", "l", 0), "files written")
        trashAll(["back.txt", "gone.txt", "last.txt"])

        var back = keyOf("back.txt")
        trash.restore(back)
        check(trash.busy, "busy while restoring")
        check(until(function () { return root.restored !== null }), "restored")
        check(!trash.busy, "not busy once restored")
        check(root.restored.id === back && root.restored.uri === root.docs + "back.txt", "the file is back: " + JSON.stringify(root.restored))
        check(support.exists("Documents/back.txt"), "the file is in its folder again")
        check(until(function () { return keyOf("back.txt") === 0 }), "the Trash no longer lists it")

        var gone = keyOf("gone.txt")
        trash.remove(gone)
        check(trash.busy, "busy while deleting for good")
        check(until(function () { return root.removedItem === gone }), "deleted for good")
        check(until(function () { return keyOf("gone.txt") === 0 && !trash.busy }), "the Trash no longer lists it")

        trash.restore(gone)
        check(until(function () { return root.failedKind !== "" }), "an item no longer in the Trash cannot be restored")

        check(support.write("Documents/good.txt", "g", 0), "file written")
        var before = trash.count
        root.removed = ""
        Operations.removeForGood(JSON.stringify([root.docs + "good.txt"]))
        check(until(function () { return root.removed.length > 0 && !support.exists("Documents/good.txt") }), "deleted for good")
        trash.reload()
        check(until(function () { return !trash.busy && trash.count === before }) && keyOf("good.txt") === 0, "not in the Trash")

        trash.empty()
        check(until(function () { return root.emptied >= 1 }), "the Trash is emptied")
        check(until(function () { return trash.count === 0 && rows.count === 0 && !trash.busy }), "nothing left in the Trash")
        check(root.tooBig.length === 0, "nothing was too big for the Trash: " + JSON.stringify(root.tooBig))
        reachedEnd = true
    }
}
