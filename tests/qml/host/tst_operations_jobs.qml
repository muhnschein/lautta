// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd
    property var started: []
    property var finished: ({})
    property var progress: ({})
    property var failures: []
    property int planId: -1
    property int transfersStarted: 0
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

    function staysQuietFor(ms) {
        support.spin(ms)
    }

    function compress(names, dest, name) {
        var uris = names.map(function (n) { return root.docs + n })
        var before = root.started.length
        Operations.compress(JSON.stringify(uris), dest, name, "zip", "")
        check(root.started.length === before + 1, "a compress job starts at once")
        return root.started[root.started.length - 1]
    }

    function testJobsAreCountedAndNumbered() {
        var first = compress(["small.txt"], root.docs, "one")
        check(first > 0, "a job has a positive number: " + first)
        check(Operations.jobsActive === 1, "one job runs: " + Operations.jobsActive)
        var second = compress(["small.txt"], root.docs, "two")
        check(second > first, "each job has its own number: " + first + ", " + second)
        check(Operations.jobsActive === 2, "two jobs run: " + Operations.jobsActive)
        check(until(function () { return root.finished[first] !== undefined && root.finished[second] !== undefined }),
              "both jobs finish")
        check(root.finished[first] && root.finished[second], "both jobs succeed")
        check(Operations.jobsActive === 0, "no job runs any more: " + Operations.jobsActive)
    }

    function testProgressComesAtMostFourTimesASecond() {
        var begun = Date.now()
        var job = compress(["big.txt"], root.docs, "big")
        check(until(function () { return root.finished[job] !== undefined }), "the big job finishes")
        check(root.finished[job] === true, "the big job succeeds")
        check(Object.keys(root.progress).every(function (j) { return root.started.indexOf(Number(j)) >= 0 }),
              "progress names only started jobs: " + JSON.stringify(root.progress))
        var took = Date.now() - begun
        var reports = root.progress[job] || 0
        check(reports <= Math.floor(took / 250) + 1, reports + " progress reports in " + took + " ms")
    }

    function testCanceledJobIsNoFailure() {
        var job = compress(["big.txt"], root.docs, "canceled")
        Operations.cancelJob(job)
        check(until(function () { return root.finished[job] !== undefined }), "the canceled job ends")
        check(root.finished[job] === false, "a canceled job does not succeed")
        staysQuietFor(200)
        check(root.failures.length === 0, "a cancel is no failure: " + JSON.stringify(root.failures))
        var broken = compress(["small.txt"], root.docs + "nowhere/", "broken")
        check(until(function () { return root.finished[broken] !== undefined }), "the broken job ends")
        check(until(function () { return root.failures.length === 1 }), "a job that cannot write fails")
        root.failures = []
    }

    function testPlansStartWithOptionsOrAreDropped() {
        check(App.setSetting("large_op_items", JSON.stringify(1)), "every copy asks first")
        root.planId = -1
        Operations.copyTo(JSON.stringify([root.docs + "small.txt", root.docs + "two.zip"]), "lautta://user-downloads/")
        check(until(function () { return root.planId >= 0 }), "the copy asks first")
        Operations.startPlanWith(root.planId, JSON.stringify({ "verifyChecksums": true }))
        check(until(function () { return root.transfersStarted === 1 }), "the copy starts with its options")
        root.planId = -1
        Operations.copyTo(JSON.stringify([root.docs + "small.txt", root.docs + "two.zip"]), "lautta://user-pictures/")
        check(until(function () { return root.planId >= 0 }), "the second copy asks first")
        Operations.discardPlan(root.planId)
        Operations.startPlan(root.planId)
        check(until(function () { return root.failures.length === 1 }), "a dropped plan cannot start")
        check(root.failures[0].kind === "NotFound" && root.transfersStarted === 1, "the dropped plan did not start")
        root.failures = []
        check(App.setSetting("large_op_items", JSON.stringify(1000)), "copies start at once again")
    }

    function testRemovingToTheTrashNamesNoTransfer() {
        Operations.remove(JSON.stringify([root.docs + "one.zip"]))
        check(until(function () { return root.removedWith !== null }), "the zip goes to the Trash")
        check(root.removedWith.trashed === 1 && root.removedWith.transfer === -1,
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
        Operations.jobStarted.connect(function (job) { root.started = root.started.concat([job]) })
        Operations.jobFinished.connect(function (job, ok) { root.finished[job] = ok })
        Operations.jobProgress.connect(function (job) { root.progress[job] = (root.progress[job] || 0) + 1 })
        Operations.failed.connect(function (kind, message) { root.failures = root.failures.concat([{ "kind": kind, "message": message }]) })
        Operations.needsSummary.connect(function (id) { root.planId = id })
        Operations.started.connect(function () { root.transfersStarted += 1 })
        Operations.removed.connect(function (trashed, transfer) { root.removedWith = { "trashed": trashed, "transfer": transfer } })
        Operations.archiveOpened.connect(function (uri, rootUri) { root.opened = rootUri })
        testJobsAreCountedAndNumbered()
        testProgressComesAtMostFourTimesASecond()
        testCanceledJobIsNoFailure()
        testPlansStartWithOptionsOrAreDropped()
        testRemovingToTheTrashNamesNoTransfer()
        testArchivesKnowWhereTheyCameFrom()
        reachedEnd = true
    }
}
