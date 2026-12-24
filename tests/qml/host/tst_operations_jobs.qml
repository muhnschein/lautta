// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd
    property var ids: []
    property var landed: []
    property var failures: []
    property int planId: -1
    property var removedWith: null
    property string opened: ""

    readonly property string docs: "lautta://user-documents/jobs/"

    SearchTestSupport { id: support }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond) {
        return Wait.until(support.spin, cond, 30)
    }

    function state(id) {
        var s = Transfers.summaryJson(id)
        return s === "" ? "" : JSON.parse(s).state
    }

    function compress(names, dest, name) {
        var uris = names.map(function (n) { return root.docs + n })
        var before = root.ids.length
        Operations.compress(JSON.stringify(uris), dest, name, "zip", "")
        check(until(function () { return root.ids.length === before + 1 }), "compressing " + name + " starts a task")
        return root.ids[root.ids.length - 1]
    }

    function testCompressingIsATaskLikeAnyOther() {
        var first = compress(["small.txt"], root.docs, "one")
        var summary = JSON.parse(Transfers.summaryJson(first))
        check(summary.kind === "compress" && summary.title === "small.txt", "it says what it does: " + JSON.stringify(summary))
        var second = compress(["small.txt", "big.txt"], root.docs, "two")
        check(until(function () { return root.landed.length === 2 }), "both finish")
        check(root.state(first) === "completed" && root.state(second) === "completed", "both succeed")
        check(JSON.stringify(root.landed.sort()) === JSON.stringify([root.docs + "one.zip", root.docs + "two.zip"]),
              "each names its new file: " + JSON.stringify(root.landed))
        check(root.failures.length === 0, "no failure is shown: " + JSON.stringify(root.failures))
    }

    function testACompressThatCannotStartSaysSo() {
        var before = root.ids.length
        Operations.compress(JSON.stringify([root.docs + "small.txt"]), root.docs + "nowhere/", "broken", "zip", "")
        check(until(function () { return root.failures.length === 1 }), "a missing folder is a failure")
        check(root.ids.length === before, "and no task")
        root.failures = []
    }

    function testPlansStartWithOptionsOrAreDropped() {
        check(App.setSetting("large_op_items", JSON.stringify(1)), "every copy asks first")
        root.planId = -1
        Operations.copyTo(JSON.stringify([root.docs + "small.txt", root.docs + "two.zip"]), "lautta://user-downloads/")
        check(until(function () { return root.planId >= 0 }), "the copy asks first")
        Operations.startPlanWith(root.planId, JSON.stringify({ "verifyChecksums": true }))
        check(until(function () { return root.ids.length === 3 }), "the copy starts with its options")
        root.planId = -1
        Operations.copyTo(JSON.stringify([root.docs + "small.txt", root.docs + "two.zip"]), "lautta://user-pictures/")
        check(until(function () { return root.planId >= 0 }), "the second copy asks first")
        Operations.discardPlan(root.planId)
        Operations.startPlan(root.planId)
        check(until(function () { return root.failures.length === 1 }), "a dropped plan cannot start")
        check(root.failures[0].kind === "NotFound" && root.ids.length === 3, "the dropped plan did not start")
        root.failures = []
        check(App.setSetting("large_op_items", JSON.stringify(1000)), "copies start at once again")
    }

    function testRemovingToTheTrashNamesNoTransfer() {
        Operations.remove(JSON.stringify([root.docs + "one.zip"]))
        check(until(function () { return root.removedWith !== null }), "the zip goes to the Trash")
        check(root.removedWith.uris[0] === root.docs + "one.zip" && root.removedWith.transfer === -1,
              "one item trashed at once, no transfer: " + JSON.stringify(root.removedWith))
    }

    function testArchivesKnowWhereTheyCameFrom() {
        check(Operations.openArchive("junk", "") === -1, "nothing opens without an address")
        root.failures = []
        Operations.openArchive(root.docs + "two.zip", "")
        check(until(function () { return root.opened !== "" }), "the zip opens")
        check(Operations.isArchive(root.opened), "its root is an archive")
        check(Operations.archiveSource(root.opened) === root.docs + "two.zip",
              "the archive knows its file: " + Operations.archiveSource(root.opened))
        check(Operations.archiveSource(root.docs) === "", "a folder is no archive")
    }

    Component.onCompleted: {
        var big = ""
        for (var i = 0; i < 4096; ++i)
            big += "line " + i + " of a file big enough to report progress while it is packed\n"
        var bigger = big + big + big + big
        check(support.write("Documents/jobs/small.txt", "small", 0), "small file written")
        check(support.write("Documents/jobs/big.txt", bigger + bigger + bigger + bigger, 0), "big file written")
        Transfers.landed.connect(function (urisJson) { root.landed = root.landed.concat(JSON.parse(urisJson)) })
        Operations.failed.connect(function (kind, message) { root.failures = root.failures.concat([{ "kind": kind, "message": message }]) })
        Operations.needsSummary.connect(function (id) { root.planId = id })
        Operations.started.connect(function (id) { root.ids = root.ids.concat([id]) })
        Operations.removed.connect(function (uris, transfer) { root.removedWith = { "uris": JSON.parse(uris), "transfer": transfer } })
        Operations.archiveOpened.connect(function (uri, rootUri) { root.opened = rootUri })
        testCompressingIsATaskLikeAnyOther()
        testACompressThatCannotStartSaysSo()
        testPlansStartWithOptionsOrAreDropped()
        testRemovingToTheTrashNamesNoTransfer()
        testArchivesKnowWhereTheyCameFrom()
        reachedEnd = true
    }
}
