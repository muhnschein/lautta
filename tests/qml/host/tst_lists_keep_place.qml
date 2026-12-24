// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root

    property bool reachedEnd
    property int removed: -1
    property int queued: 0
    readonly property int rowHeight: 40
    readonly property int amount: 40
    readonly property string docs: "lautta://user-documents/"
    readonly property var names: files()

    width: 480
    height: 400

    SearchTestSupport { id: support }
    ViewerNotes { id: tools }
    TrashModel { id: trash }
    RecentsModel { id: recents }
    TransfersModel { id: transfers }

    Component {
        id: row

        Item {
            readonly property string title: name

            width: 480
            height: root.rowHeight
        }
    }

    ListView { id: trashList; anchors.fill: parent; model: trash; delegate: row; section.property: "dateGroup" }
    ListView { id: recentList; anchors.fill: parent; model: recents; delegate: row; section.property: "dateGroup" }
    ListView { id: activityList; anchors.fill: parent; model: transfers; delegate: row; section.property: "group" }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond, what) {
        check(Wait.until(support.spin, cond, 30), what)
    }

    function files() {
        var out = []
        for (var i = 0; i < amount; ++i)
            out.push("f" + ("0" + i).slice(-2) + ".txt")
        return out
    }

    function topName(list) {
        list.forceLayout()
        return list.itemAt(10, list.contentY + 1).title
    }

    function toMiddle(list) {
        list.forceLayout()
        list.positionViewAtIndex(20, ListView.Beginning)
        check(topName(list) !== "" && list.contentY > 10 * rowHeight, "the list stands in its middle")
        return topName(list)
    }

    function role(model, at, name) {
        var ids = { "trashId": 0x100, "itemId": 0x100, "transferId": 257 }
        return model.data(model.index(at, 0), ids[name])
    }

    function testTrash() {
        Operations.remove(JSON.stringify(names.map(function (n) { return docs + n })))
        until(function () { return root.removed === amount }, "all files are in the Trash")
        trash.reload()
        until(function () { return trash.count === amount }, "the Trash lists them")
        var before = toMiddle(trashList)
        trash.restore(role(trash, 22, "trashId"))
        until(function () { return trash.count === amount - 1 }, "one file is restored")
        check(topName(trashList) === before, "Restore leaves the Trash at " + before + ", not " + topName(trashList))
        trash.remove(role(trash, 22, "trashId"))
        until(function () { return trash.count === amount - 2 }, "one file is deleted")
        check(topName(trashList) === before, "Delete now leaves the Trash at " + before + ", not " + topName(trashList))
        trash.empty()
        until(function () { return trash.count === 0 && !trash.busy }, "the Trash is empty")
    }

    function testRecents() {
        names.forEach(function (n) { tools.noteOpened(docs + n) })
        until(function () {
            recents.reload()
            return recents.count === amount
        }, "Recents list all files")
        var before = toMiddle(recentList)
        recents.remove(role(recents, 22, "itemId"))
        until(function () { return recents.count === amount - 1 }, "one file is out of Recents")
        check(topName(recentList) === before, "removing leaves Recents at " + before + ", not " + topName(recentList))
    }

    function copy(n) {
        var before = root.queued
        Transfers.queueCopy(JSON.stringify([docs + n]), "lautta://user-downloads/")
        until(function () { return root.queued !== before }, "the copy of " + n + " is queued")
        var id = root.queued
        until(function () {
            var s = Transfers.summaryJson(id)
            return s !== "" && JSON.parse(s).state === "completed"
        }, "the copy of " + n + " is done")
        return id
    }

    function testActivity() {
        names.forEach(copy)
        until(function () { return transfers.count === amount }, "Activity lists all copies")
        var before = toMiddle(activityList)
        Transfers.removeFromHistory(role(transfers, 22, "transferId"))
        until(function () { return transfers.count === amount - 1 }, "one task is removed")
        check(topName(activityList) === before,
              "removing a task leaves Activity at " + before + ", not " + topName(activityList))
    }

    Component.onCompleted: {
        Operations.removed.connect(function (urisJson) { root.removed = JSON.parse(urisJson).length })
        Transfers.queued.connect(function (id) { root.queued = id })
        check(names.every(function (n) { return support.write("Documents/" + n, n, 0) }), "files written")
        testRecents()
        testActivity()
        testTrash()
        reachedEnd = true
    }
}
