// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import "../../qml/pages"
import "../../qml/components/Args.js" as Args
import "../../qml/components/ErrorText.js" as ErrorText
import "../../qml/components/transfers/TransferText.js" as TransferText
import "../../qml/components/Access.js" as Access

ApplicationWindow {
    id: test
    property bool reachedEnd

    function same(got, want, what) {
        if (got !== want)
            console.error("FAILED: " + what + ": \"" + got + "\", not \"" + want + "\"")
    }

    function checkPermission() {
        same(ErrorText.message("PermissionDenied", { "item": "a.mp4", "open": true }),
             qsTrId("lautta-err-permission-open").arg("a.mp4"), "reading says open")
        same(ErrorText.message("PermissionDenied", { "open": true }),
             qsTrId("lautta-err-permission-open-unnamed"), "reading unnamed says open")
        same(ErrorText.message("PermissionDenied", { "location": "Documents", "open": true }),
             qsTrId("lautta-err-permission-open").arg("Documents"), "reading a folder names its location")
        same(ErrorText.message("PermissionDenied", { "item": "a.txt" }),
             qsTrId("lautta-err-permission").arg("a.txt"), "change says change")
        same(ErrorText.message("PermissionDenied", {}),
             qsTrId("lautta-err-permission-unnamed"), "change unnamed says change")
    }

    function checkConnectionLost() {
        same(ErrorText.message("ConnectionLost", { "item": "a.mp4", "location": "NAS", "open": true }),
             qsTrId("lautta-err-unreachable").arg("NAS"), "an open file that can't be reopened promises no retry")
        same(ErrorText.message("ConnectionLost", { "open": true }),
             qsTrId("lautta-err-unreachable-unnamed"), "unnamed open file promises no retry")
        same(ErrorText.message("ConnectionLost", { "location": "NAS" }),
             qsTrId("lautta-err-connection-lost").arg("NAS"), "a change that failed asks to try again")
        same(ErrorText.message("ConnectionLost", {}),
             qsTrId("lautta-err-connection-lost-unnamed"), "unnamed place asks to try again")
    }

    function checkNoSpace() {
        same(ErrorText.message("NoSpace", { "location": "NAS" }), qsTrId("lautta-err-no-space").arg("NAS"),
             "a full place is named")
        same(ErrorText.message("NoSpace", { "item": "a.7z", "location": "NAS", "open": true }),
             qsTrId("lautta-err-no-space-unnamed"), "opening needs space on the phone, not on the server")
        same(ErrorText.message("NoSpace", { "item": "a.pdf", "location": "NAS", "fetched": true }),
             qsTrId("lautta-err-no-space-unnamed"), "sharing fetches the file to the phone first")
    }

    function checkPasswords() {
        same(ErrorText.message("PasswordRequired", { "item": "a.zip" }),
             qsTrId("lautta-err-password-required").arg("a.zip"), "locked names the file")
        same(ErrorText.message("PasswordRequired", {}),
             qsTrId("lautta-err-password-required-unnamed"), "locked unnamed")
        same(ErrorText.message("WrongPassword", { "item": "a.7z" }),
             qsTrId("lautta-err-wrong-password").arg("a.7z"), "wrong password names the file")
        same(ErrorText.message("WrongPassword", {}),
             qsTrId("lautta-err-wrong-password-unnamed"), "wrong password unnamed")
    }

    function checkPartlyPlayable() {
        same(ErrorText.message("PartlyPlayable", { "item": "a.mkv", "location": "Videos", "open": true }),
             qsTrId("lautta-err-partly-playable"), "no file name, the header shows it")
    }

    function checkItemStates() {
        var cases = [
            ["copy", "", "lautta-xfr-item-copying"],
            ["move", "", "lautta-xfr-item-moving"],
            ["delete", "", "lautta-xfr-item-deleting"],
            ["trash", "", "lautta-xfr-item-trashing"],
            ["compress", "", "lautta-xfr-item-compressing"],
            ["extract", "", "lautta-xfr-item-extracting"],
            ["move", "upload", "lautta-xfr-item-uploading"],
            ["copy", "download", "lautta-xfr-item-downloading"],
            ["", "", "lautta-xfr-item-copying"]
        ]
        for (var i = 0; i < cases.length; ++i) {
            var c = cases[i]
            same(TransferText.itemStatus("running", "dir", 0, c[1], c[0]), qsTrId(c[2]),
                 "running item of " + c[0] + " " + c[1])
        }
    }

    function checkCanceledItems() {
        var shown = TransferText.itemState("pending", "canceled")
        same(TransferText.itemStatus(shown, "file", 0, "", "copy"), qsTrId("lautta-xfr-canceled"),
             "unfinished item of cancelled task")
        same(TransferText.itemIcon(shown), "image://theme/icon-m-dismiss", "cancelled item icon")
        same(TransferText.itemStatus("done", "file", 5, "", "compress"), qsTrId("lautta-xfr-completed"),
             "a compressed file: no size, only the size before packing is known")
        same(TransferText.itemState("pending", "paused"), "pending", "paused task keeps queued items")
        same(TransferText.itemState("done", "canceled"), "done", "done item of cancelled task stays done")
    }

    function checkPending() {
        same(TransferText.pendingBody(true), qsTrId("lautta-xfr-note-pending-body"), "resume at start")
        same(TransferText.pendingBody(false), qsTrId("lautta-xfr-note-pending-manual-body"), "no resume at start")
        same(TransferText.pendingCover(2, true), qsTrId("lautta-xfr-cover-pending", 2), "cover, resume at start")
        same(TransferText.pendingCover(2, false), qsTrId("lautta-xfr-cover-stopped", 2), "cover, no resume at start")
    }

    function checkLevels() {
        same(Access.name("read"), qsTrId("lautta-access-read"), "Read only")
        same(Access.name("read-add"), qsTrId("lautta-access-read-add"), "Read and add")
        same(Access.name("add"), qsTrId("lautta-access-add"), "Add only")
        same(Access.name("full"), "", "full access has no notice")
        same(Access.name(""), "", "no level, no notice")
        same(TransferText.refused("read", "NAS"), qsTrId("lautta-xfr-refused-read").arg("NAS"),
             "stopped by a narrower level says what is left")
        same(TransferText.refused("read-add", "NAS"), qsTrId("lautta-xfr-refused-read-add").arg("NAS"), "read and add")
        same(TransferText.refused("add", "NAS"), qsTrId("lautta-xfr-refused-add").arg("NAS"), "add only")
        var ended = { "group": "history", "state": "failed", "itemsFailed": 1, "itemsDone": 0, "finishedMs": -1,
                      "refusedLevel": "read", "refusedName": "NAS" }
        same(TransferText.status(ended, false), qsTrId("lautta-xfr-refused-read").arg("NAS"),
             "the details of a task stopped by a narrower level say why")
        ended.refusedLevel = ""
        same(TransferText.status(ended, false), qsTrId("lautta-xfr-failed"), "any other failure")
    }

    function checkBarDoing() {
        var cases = [
            ["copy", "local", "copying"],
            ["copy", "remote", "copying"],
            ["copy", "upload", "uploading"],
            ["copy", "download", "downloading"],
            ["move", "upload", "moving"],
            ["move", "download", "moving"],
            ["delete", "delete", "deleting"],
            ["trash", "delete", "trashing"],
            ["compress", "upload", "compressing"],
            ["extract", "download", "extracting"]
        ]
        for (var i = 0; i < cases.length; ++i)
            same(TransferText.barDoing({ "kind": cases[i][0], "direction": cases[i][1] }),
                 qsTrId("lautta-xfr-item-" + cases[i][2]), "the bar on a " + cases[i][0] + " " + cases[i][1])
    }

    function checkBarStatus() {
        var s = { "kind": "copy", "direction": "local", "itemsDone": 97, "itemsFailed": 3 }
        var status = function (mode, reason, eta) { return TransferText.barStatus(mode, s, reason, eta) }
        same(status("running", "", 20), qsTrId("lautta-xfr-time-left").arg(TransferText.duration(20)), "running: the time left")
        same(status("running", "", 0), "", "no 0:00 left")
        same(status("running", "", -1), "", "no time known")
        same(status("question", "", -1), qsTrId("lautta-bar-question"), "a question")
        same(status("waiting", "network", -1), qsTrId("lautta-bar-wait-network"), "no network")
        same(status("waiting", "volume", -1), qsTrId("lautta-bar-wait-volume"), "no card or drive")
        same(status("waiting", "bridge", -1), qsTrId("lautta-bar-wait-bridge"), "no connection")
        same(status("waiting", "", -1), qsTrId("lautta-bar-wait"), "tasks that wait for different things")
        same(status("paused", "", -1), qsTrId("lautta-bar-paused"), "paused")
        same(status("failed", "", -1), qsTrId("lautta-bar-items-failed", 3), "partly failed: how many")
        s.itemsDone = 0
        same(status("failed", "", -1), qsTrId("lautta-bar-failed"), "nothing copied: failed")
    }

    function checkBarText() {
        var s = { "kind": "copy", "direction": "local", "itemsDone": 0, "itemsFailed": 1 }
        var text = function (mode, count, eta) { return TransferText.barText(mode, s, count, "", eta) }
        var both = function (what, status) { return Args.fill(qsTrId("lautta-bar-status"), what, status) }
        var copying = qsTrId("lautta-xfr-item-copying")
        var left = qsTrId("lautta-xfr-time-left").arg(TransferText.duration(80))
        same(text("running", 1, -1), copying, "one task without a time")
        same(text("running", 1, 80), both(copying, left), "one task and its time")
        same(text("running", 3, -1), qsTrId("lautta-bar-tasks", 3), "several without a time")
        same(text("running", 3, 80), both(qsTrId("lautta-bar-tasks", 3), left), "several and their time")
        same(text("paused", 2, -1), both(qsTrId("lautta-bar-tasks", 2), qsTrId("lautta-bar-paused")), "several paused")
        same(text("question", 2, -1), both(copying, qsTrId("lautta-bar-question")), "a question names its task")
        same(text("failed", 1, -1), both(copying, qsTrId("lautta-bar-failed")), "one failed")
        same(text("failed", 2, -1), qsTrId("lautta-bar-tasks-failed", 2), "several failed")
    }

    function checkActivityRows() {
        var row = function (more) {
            var r = { "group": "active", "dateGroup": "inProgress", "kind": "copy", "state": "running",
                      "title": "a.txt", "direction": "local", "waitReason": "", "bytesDone": 1048576,
                      "bytesTotal": 4194304, "rate": 1024, "eta": 240, "itemsDone": 0, "itemsTotal": 1,
                      "itemsFailed": 0, "destName": "Documents", "finishedMs": -1, "questions": 0 }
            for (var key in more)
                r[key] = more[key]
            return r
        }
        var progress = qsTrId("lautta-xfr-progress").arg(TransferText.size(1048576)).arg(TransferText.size(4194304))
        same(TransferText.rowLine(row({}), false),
             progress + " · " + qsTrId("lautta-xfr-time-left").arg(TransferText.duration(240)),
             "a running task says how far and how long, not how fast")
        same(TransferText.rowLine(row({ "rate": 0 }), false), progress, "no time left without a rate")
        var preparing = row({ "state": "preparing", "bytesDone": 0, "bytesTotal": 0, "rate": 0 })
        same(TransferText.rowLine(preparing, false), qsTrId("lautta-xfr-preparing"), "a task that is still read in")
        var empty = row({ "kind": "delete", "bytesDone": 0, "bytesTotal": 0, "rate": 0, "itemsDone": 250, "itemsTotal": 1000 })
        var counted = qsTrId("lautta-xfr-items-progress").arg(250).arg(1000)
        same(TransferText.rowLine(empty, false), counted, "a task of empty items counts items, not bytes")
        same(TransferText.status(empty, false), counted, "its status counts items too")
        same(TransferText.amountLine(row({}), 0, -1), progress, "a task with bytes counts bytes")
        same(TransferText.doneFraction(empty), 0.25, "its bar moves by items")
        same(TransferText.doneFraction(row({})), 0.25, "a task with bytes moves by bytes")
        same(TransferText.doneFraction(row({ "bytesTotal": 0, "itemsTotal": 0 })), 0, "nothing to do: an empty bar")
        same(TransferText.rowLine(row({ "state": "queued", "bytesDone": 0 }), false), qsTrId("lautta-xfr-queued"),
             "a queued task says so")
        same(TransferText.rowLine(row({ "group": "waiting", "state": "waiting", "waitReason": "question", "questions": 2 }), false),
             qsTrId("lautta-xfr-needs-answer", 2), "a task with questions asks for an answer")
        same(TransferText.rowLine(row({ "group": "waiting", "state": "waiting", "waitReason": "network" }), false),
             qsTrId("lautta-xfr-wait-network"), "a waiting task says what it waits for")
        same(TransferText.rowLine(row({ "group": "waiting", "state": "waiting", "waitReason": "copying" }), false),
             qsTrId("lautta-xfr-wait-copying"), "a delete that waits for a copy says so")
        var ended = { "group": "history", "dateGroup": "today", "finishedMs": new Date(2026, 10, 27, 18, 2).getTime() }
        same(TransferText.rowLine(row(ended), false), "", "a task that went well says nothing more")
        ended.state = "canceled"
        same(TransferText.rowLine(row(ended), false), qsTrId("lautta-xfr-canceled"), "a cancelled task says so")
        ended.state = "failed"
        ended.itemsDone = 3
        ended.itemsFailed = 2
        ended.itemsTotal = 5
        same(TransferText.rowLine(row(ended), false), qsTrId("lautta-xfr-failed-of", 2).arg(5), "partly failed: how many of all")
        same(TransferText.stateGlyph(row(ended)), "image://theme/icon-s-warning", "a failure has the warning glyph")
        same(TransferText.rowWarns(row(ended)), true, "a failure is in the warning colour")
        ended.itemsDone = 0
        same(TransferText.rowLine(row(ended), false), qsTrId("lautta-xfr-failed"), "nothing done: failed")
        same(TransferText.rowTime(row(ended)), Format.formatDate(new Date(ended.finishedMs), Formatter.TimeValue),
             "a task from today shows its time")
        ended.dateGroup = "yesterday"
        same(TransferText.rowTime(row(ended)), Format.formatDate(new Date(ended.finishedMs), Formatter.TimeValue),
             "a task from yesterday shows its time, under its section")
        ended.dateGroup = "last7Days"
        same(TransferText.rowTime(row(ended)), Format.formatDate(new Date(ended.finishedMs), Formatter.DateMediumWithoutYear),
             "an older task shows its day")
        ended.dateGroup = "older"
        same(TransferText.rowTime(row(ended)), Format.formatDate(new Date(ended.finishedMs), Formatter.DateMedium),
             "a much older task shows its year")
        same(TransferText.rowTime(row({})), "", "a running task has no time")
        same(TransferText.stateGlyph(row({})), "", "a running task has no glyph")
        same(TransferText.rowWarns(row({})), false, "a running task is not a warning")
        same(TransferText.stateGlyph(row({ "group": "waiting", "state": "waiting", "waitReason": "network" })),
             "image://theme/icon-s-time", "a waiting task has the clock")
        same(TransferText.stateGlyph(row({ "group": "paused", "state": "paused" })), "image://theme/icon-m-pause",
             "a paused task has the pause glyph")
        same(TransferText.stateGlyph(row({ "group": "waiting", "state": "waiting", "waitReason": "question", "questions": 1 })),
             "image://theme/icon-s-warning", "a task with questions has the warning glyph")
        var parts = function (more) {
            var p = TransferText.titleParts(row(more))
            return p.before + p.rest
        }
        same(parts({}), qsTrId("lautta-xfr-title-copying-one").arg("a.txt").arg("Documents"), "a running task is doing it")
        same(parts({ "state": "preparing" }), parts({}), "and so is one that is prepared")
        same(parts({ "state": "queued" }), qsTrId("lautta-xfr-title-copy-one").arg("a.txt").arg("Documents"),
             "a queued task is still to do")
        same(parts({ "group": "history", "state": "completed" }),
             qsTrId("lautta-xfr-title-copied-one").arg("a.txt").arg("Documents"), "a finished task is done")
        same(parts({ "kind": "trash", "itemsTotal": 3 }), qsTrId("lautta-xfr-title-trashing-many", 3),
             "a move to trash never says it deletes")
        same(parts({ "kind": "trash", "itemsTotal": 1 }), qsTrId("lautta-xfr-title-trashing-one").arg("a.txt"),
             "one item moving to trash")
    }

    function checkSkippedItems() {
        var done = function (more) {
            var r = { "group": "history", "dateGroup": "today", "kind": "copy", "state": "completed",
                      "title": "a.txt", "direction": "local", "waitReason": "", "bytesDone": 0, "bytesTotal": 0,
                      "rate": 0, "eta": -1, "itemsDone": 3, "itemsTotal": 3, "itemsFailed": 0, "itemsSkipped": 1,
                      "destName": "Documents", "finishedMs": -1, "questions": 0 }
            for (var key in more)
                r[key] = more[key]
            return r
        }
        var parts = function (r) {
            var p = TransferText.titleParts(r)
            return p.before + p.rest
        }
        same(parts(done({})), qsTrId("lautta-xfr-title-copied-many", 2).arg("Documents"),
             "a copy with one skipped counts only what it copied")
        same(TransferText.title(done({ "kind": "move" })), qsTrId("lautta-xfr-title-moved-many", 2).arg("Documents"),
             "a move with one skipped counts only what it moved")
        same(TransferText.rowLine(done({}), false), qsTrId("lautta-xfr-skipped", 1), "its row says how many were skipped")
        same(TransferText.status(done({}), false), qsTrId("lautta-xfr-completed") + " · " + qsTrId("lautta-xfr-skipped", 1),
             "the details say it completed with one skipped")
        var one = done({ "direction": "download", "itemsDone": 1, "itemsTotal": 1 })
        same(TransferText.title(one), qsTrId("lautta-xfr-title-download-one").arg("a.txt"),
             "a skipped download never says it downloaded")
        same(parts(done({ "itemsSkipped": 3 })), qsTrId("lautta-xfr-title-copy-many", 3).arg("Documents"),
             "all skipped: the task, not a claim it copied")
        same(TransferText.rowLine(done({ "itemsSkipped": 0 }), false), "", "nothing skipped: no extra line")
        same(parts(done({ "itemsSkipped": 0 })), qsTrId("lautta-xfr-title-copied-many", 3).arg("Documents"),
             "nothing skipped: all counted")
    }

    function checkPicker(picker) {
        same(picker.rootStatus("attention", "auth-failed", "NAS"), qsTrId("lautta-attention-auth-title"),
             "sign-in failure is words, not its code")
        same(picker.rootStatus("attention", "server-identity-changed", "NAS"),
             qsTrId("lautta-attention-identity-title"), "changed identity is words, not its code")
        same(picker.rootStatus("offline", "", "NAS"), qsTrId("lautta-err-unreachable").arg("NAS"),
             "offline server can't be reached")
        same(picker.rootStatus("connecting", "", "NAS"), "", "connecting server is not called unreachable")
        same(picker.rootStatus("ready", "", "NAS"), "", "ready server has no line")
    }

    initialPage: Component {
        ShareTargetPage {
            id: picker
            Component.onCompleted: {
                test.checkPermission()
                test.checkConnectionLost()
                test.checkNoSpace()
                test.checkPasswords()
                test.checkPartlyPlayable()
                test.checkItemStates()
                test.checkCanceledItems()
                test.checkPending()
                test.checkLevels()
                test.checkBarDoing()
                test.checkBarStatus()
                test.checkBarText()
                test.checkActivityRows()
                test.checkSkippedItems()
                test.checkPicker(picker)
                test.reachedEnd = true
            }
        }
    }
}
