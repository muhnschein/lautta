// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library
.import "../Args.js" as Args
.import Sailfish.Silica 1.0 as Silica
.import "../PlaceText.js" as PlaceText

function size(bytes) {
    return Silica.Format.formatFileSize(bytes)
}

function duration(seconds) {
    return Silica.Format.formatDuration(seconds, Silica.Formatter.DurationShort)
}

function when(ms) {
    return Silica.Format.formatDate(new Date(ms), Silica.Formatter.TimepointRelative)
}

function percent(done, total) {
    return total > 0 ? Math.min(100, Math.floor(done * 100 / total)) : 0
}

var IMPERATIVE = 0
var ONGOING = 1
var ENDED = 2

function withArgs(texts, first, second) {
    return texts.map(function (text) {
        return Args.fill(text, first, second)
    })
}

function transferred(r) {
    return Math.max(0, r.itemsTotal - (r.itemsSkipped || 0))
}

function forms(r) {
    var one = r.itemsTotal <= 1
    var n = r.itemsTotal
    var m = transferred(r)
    switch (r.kind) {
    case "copy":
        if (one && r.direction === "download")
            return withArgs([
                //% "Download %1"
                qsTrId("lautta-xfr-title-download-one"),
                //% "Downloading %1"
                qsTrId("lautta-xfr-title-downloading-one"),
                //% "Downloaded %1"
                qsTrId("lautta-xfr-title-downloaded-one")], r.title)
        if (one && r.direction !== "upload")
            return withArgs([
                //% "Copy %1 to %2"
                qsTrId("lautta-xfr-title-copy-one"),
                //% "Copying %1 to %2"
                qsTrId("lautta-xfr-title-copying-one"),
                //% "Copied %1 to %2"
                qsTrId("lautta-xfr-title-copied-one")], r.title, r.destName)
        if (!one)
            return withArgs([
                //% "Copy %n items to %1"
                qsTrId("lautta-xfr-title-copy-many", n),
                //% "Copying %n items to %1"
                qsTrId("lautta-xfr-title-copying-many", n),
                //% "Copied %n items to %1"
                qsTrId("lautta-xfr-title-copied-many", m)], r.destName)
        break
    case "move":
        if (one)
            return withArgs([
                //% "Move %1 to %2"
                qsTrId("lautta-xfr-title-move-one"),
                //% "Moving %1 to %2"
                qsTrId("lautta-xfr-title-moving-one"),
                //% "Moved %1 to %2"
                qsTrId("lautta-xfr-title-moved-one")], r.title, r.destName)
        return withArgs([
            //% "Move %n items to %1"
            qsTrId("lautta-xfr-title-move-many", n),
            //% "Moving %n items to %1"
            qsTrId("lautta-xfr-title-moving-many", n),
            //% "Moved %n items to %1"
            qsTrId("lautta-xfr-title-moved-many", m)], r.destName)
    case "delete":
        if (one)
            return withArgs([
                //% "Delete %1"
                qsTrId("lautta-xfr-title-delete-one"),
                //% "Deleting %1"
                qsTrId("lautta-xfr-title-deleting-one"),
                //% "Deleted %1"
                qsTrId("lautta-xfr-title-deleted-one")], r.title)
        return [
            //% "Delete %n items"
            qsTrId("lautta-xfr-title-delete-many", n),
            //% "Deleting %n items"
            qsTrId("lautta-xfr-title-deleting-many", n),
            //% "Deleted %n items"
            qsTrId("lautta-xfr-title-deleted-many", m)]
    case "trash":
        if (one)
            return withArgs([
                //% "Move %1 to trash"
                qsTrId("lautta-xfr-title-trash-one"),
                //% "Moving %1 to trash"
                qsTrId("lautta-xfr-title-trashing-one"),
                //% "Moved %1 to trash"
                qsTrId("lautta-xfr-title-trashed-one")], r.title)
        return [
            //% "Move %n items to trash"
            qsTrId("lautta-xfr-title-trash-many", n),
            //% "Moving %n items to trash"
            qsTrId("lautta-xfr-title-trashing-many", n),
            //% "Moved %n items to trash"
            qsTrId("lautta-xfr-title-trashed-many", m)]
    case "compress":
        if (one)
            return withArgs([
                //% "Compress %1"
                qsTrId("lautta-xfr-title-compress-one"),
                //% "Compressing %1"
                qsTrId("lautta-xfr-title-compressing-one"),
                //% "Compressed %1"
                qsTrId("lautta-xfr-title-compressed-one")], r.title)
        return [
            //% "Compress %n items"
            qsTrId("lautta-xfr-title-compress-many", n),
            //% "Compressing %n items"
            qsTrId("lautta-xfr-title-compressing-many", n),
            //% "Compressed %n items"
            qsTrId("lautta-xfr-title-compressed-many", m)]
    case "extract":
        return withArgs([
            //% "Extract %1 to %2"
            qsTrId("lautta-xfr-title-extract"),
            //% "Extracting %1 to %2"
            qsTrId("lautta-xfr-title-extracting"),
            //% "Extracted %1 to %2"
            qsTrId("lautta-xfr-title-extracted")], r.title, r.destName)
    default:
        break
    }
    return withArgs([
        //% "Upload %1 to %2"
        qsTrId("lautta-xfr-title-upload-one"),
        //% "Uploading %1 to %2"
        qsTrId("lautta-xfr-title-uploading-one"),
        //% "Uploaded %1 to %2"
        qsTrId("lautta-xfr-title-uploaded-one")], r.title, r.destName)
}

function nothingMoved(r) {
    return r.itemsTotal > 0 && transferred(r) === 0
}

function endedForm(r) {
    return nothingMoved(r) ? IMPERATIVE : ENDED
}

function title(r) {
    return forms(r)[r.state === "completed" ? endedForm(r) : IMPERATIVE]
}

function titleParts(r) {
    return PlaceText.around(function (dest) {
        var marked = {}
        for (var key in r)
            marked[key] = r[key]
        marked.destName = dest
        return forms(marked)[r.state === "completed" ? endedForm(r) : r.state === "running" || preparing(r) ? ONGOING : IMPERATIVE]
    }, r.destName)
}

function preparing(r) {
    return r.state === "preparing"
}

function toServer(direction) {
    return direction === "upload" || direction === "remote"
}

function skipped(r) {
    //% "%n skipped"
    return qsTrId("lautta-xfr-skipped", r.itemsSkipped)
}

function progressLine(done, total, rate, eta) {
    //% "%1 of %2"
    var text = Args.fill(qsTrId("lautta-xfr-progress"), size(done), size(total))
    if (rate > 0)
        //% "%1/s"
        text += " · " + qsTrId("lautta-xfr-rate").arg(size(rate))
    if (rate > 0 && eta >= 0)
        text += " · " + duration(eta)
    return text
}

function amountLine(r, rate, eta) {
    if (preparing(r))
        //% "Preparing"
        return qsTrId("lautta-xfr-preparing")
    if (r.bytesTotal > 0)
        return progressLine(r.bytesDone, r.bytesTotal, rate, eta)
    //% "%1 of %2 items"
    return Args.fill(qsTrId("lautta-xfr-items-progress"), r.itemsDone, r.itemsTotal)
}

function doneFraction(r) {
    if (r.bytesTotal > 0)
        return Math.min(1, r.bytesDone / r.bytesTotal)
    return r.itemsTotal > 0 ? Math.min(1, r.itemsDone / r.itemsTotal) : 0
}

function timeLeft(seconds) {
    //% "%1 left"
    return qsTrId("lautta-xfr-time-left").arg(duration(seconds))
}

function etaLine(rate, eta) {
    if (rate <= 0)
        return ""
    var text = qsTrId("lautta-xfr-rate").arg(size(rate))
    if (eta >= 0)
        text += " · " + timeLeft(eta)
    return text
}

function waitReason(reason) {
    switch (reason) {
    case "network":
        //% "Waiting for network"
        return qsTrId("lautta-xfr-wait-network")
    case "volume":
        //% "Waiting for the memory card or USB drive"
        return qsTrId("lautta-xfr-wait-volume")
    case "bridge":
        //% "Waiting for the connection"
        return qsTrId("lautta-xfr-wait-bridge")
    case "copying":
        //% "Waiting until these files are copied"
        return qsTrId("lautta-xfr-wait-copying")
    default:
        //% "Waiting for your answer"
        return qsTrId("lautta-xfr-wait-question")
    }
}

function needsAnswer(questions) {
    //% "Needs an answer: %n conflicts"
    return qsTrId("lautta-xfr-needs-answer", questions)
}

function status(r, restored) {
    switch (r.group) {
    case "active":
        if (r.state === "queued" && r.bytesDone === 0)
            //% "Queued"
            return qsTrId("lautta-xfr-queued")
        return amountLine(r, r.rate, r.eta)
    case "waiting":
        return waitReason(r.waitReason)
    case "paused":
        //% "Paused at %1%"
        var paused = qsTrId("lautta-xfr-paused-at").arg(Math.floor(doneFraction(r) * 100))
        //% "resumes from where it stopped"
        return restored ? paused + " · " + qsTrId("lautta-xfr-resumes") : paused
    default:
        return r.refusedLevel ? refused(r.refusedLevel, r.refusedName) : historyLine(r)
    }
}

function rowLine(r, restored) {
    if (r.questions > 0)
        return needsAnswer(r.questions)
    if (r.group === "history")
        return outcome(r)
    if (r.group === "active" && r.state === "running") {
        var text = amountLine(r, 0, -1)
        return r.rate > 0 && r.eta >= 0 ? text + " · " + timeLeft(r.eta) : text
    }
    return status(r, restored)
}

function outcome(r) {
    if (r.state === "canceled")
        return qsTrId("lautta-xfr-canceled")
    if (r.state === "failed" && r.itemsFailed > 0 && r.itemsDone > 0)
        //% "%n of %1 failed"
        return qsTrId("lautta-xfr-failed-of", r.itemsFailed).arg(r.itemsTotal)
    if (r.state === "failed")
        return qsTrId("lautta-xfr-failed")
    if (r.state === "completed" && r.itemsSkipped > 0)
        return skipped(r)
    return ""
}

function rowWarns(r) {
    return r.questions > 0 || (r.group === "history" && r.state === "failed")
}

function stateGlyph(r) {
    if (rowWarns(r))
        return "image://theme/icon-s-warning"
    if (r.group === "waiting")
        return "image://theme/icon-s-time"
    if (r.group === "paused")
        return "image://theme/icon-m-pause"
    return ""
}

function rowTime(r) {
    if (r.finishedMs < 0)
        return ""
    var at = new Date(r.finishedMs)
    if (r.dateGroup === "today" || r.dateGroup === "yesterday")
        return Silica.Format.formatDate(at, Silica.Formatter.TimeValue)
    return Silica.Format.formatDate(at, r.dateGroup === "older" ? Silica.Formatter.DateMedium
                                                                 : Silica.Formatter.DateMediumWithoutYear)
}

function historyLine(r) {
    var at = r.finishedMs >= 0 ? when(r.finishedMs) : ""
    var text
    if (r.state === "canceled")
        //% "Cancelled"
        text = qsTrId("lautta-xfr-canceled")
    else if (r.state === "failed" && r.itemsFailed > 0 && r.itemsDone > 0)
        //% "Completed with %n failures"
        text = qsTrId("lautta-xfr-completed-failures", r.itemsFailed)
    else if (r.state === "failed")
        //% "Failed"
        text = qsTrId("lautta-xfr-failed")
    else
        //% "Completed"
        text = qsTrId("lautta-xfr-completed")
    if (r.state === "completed" && r.itemsSkipped > 0)
        text += " · " + skipped(r)
    return at.length > 0 ? text + " · " + at : text
}

function directionIcon(direction) {
    switch (direction) {
    case "upload":
        return "image://theme/icon-m-cloud-upload"
    case "download":
        return "image://theme/icon-m-cloud-download"
    case "delete":
        return "image://theme/icon-m-delete"
    default:
        return "image://theme/icon-m-transfer"
    }
}

function itemState(state, transferState) {
    return transferState === "canceled" && state === "pending" ? "canceled" : state
}

function itemIcon(state) {
    switch (state) {
    case "done":
        return "image://theme/icon-m-acknowledge"
    case "failed":
        return "image://theme/icon-m-warning"
    case "skipped":
    case "canceled":
        return "image://theme/icon-m-dismiss"
    case "needs-answer":
        return "image://theme/icon-m-question"
    case "running":
        return "image://theme/icon-m-transfer"
    default:
        return "image://theme/icon-m-clock"
    }
}

function pendingBody(autoResume) {
    return autoResume
        //% "They resume when you open Lautta again."
        ? qsTrId("lautta-xfr-note-pending-body")
        //% "Resume them in Activity when you open Lautta."
        : qsTrId("lautta-xfr-note-pending-manual-body")
}

function pendingCover(count, autoResume) {
    return autoResume
        //% "%n tasks will resume when you open Lautta again"
        ? qsTrId("lautta-xfr-cover-pending", count)
        //% "%n tasks stopped"
        : qsTrId("lautta-xfr-cover-stopped", count)
}

function itemRunning(op, direction) {
    if (direction === "upload")
        //% "Uploading"
        return qsTrId("lautta-xfr-item-uploading")
    if (direction === "download")
        //% "Downloading"
        return qsTrId("lautta-xfr-item-downloading")
    switch (op) {
    case "move":
        //% "Moving"
        return qsTrId("lautta-xfr-item-moving")
    case "delete":
        //% "Deleting"
        return qsTrId("lautta-xfr-item-deleting")
    case "trash":
        //% "Moving to trash"
        return qsTrId("lautta-xfr-item-trashing")
    case "compress":
        //% "Compressing"
        return qsTrId("lautta-xfr-item-compressing")
    case "extract":
        //% "Extracting"
        return qsTrId("lautta-xfr-item-extracting")
    default:
        //% "Copying"
        return qsTrId("lautta-xfr-item-copying")
    }
}

function itemStatus(state, kind, sizeBytes, direction, op) {
    var label
    switch (state) {
    case "done":
        //% "Completed"
        label = qsTrId("lautta-xfr-completed")
        break
    case "running":
        label = itemRunning(op, direction)
        break
    case "skipped":
        //% "Skipped"
        label = qsTrId("lautta-xfr-item-skipped")
        break
    case "needs-answer":
        //% "Needs an answer"
        label = qsTrId("lautta-xfr-item-needs-answer")
        break
    case "canceled":
        //% "Cancelled"
        label = qsTrId("lautta-xfr-canceled")
        break
    default:
        //% "Queued"
        label = qsTrId("lautta-xfr-queued")
    }
    return kind === "dir" || op === "compress" || sizeBytes <= 0 ? label : label + " · " + size(sizeBytes)
}

function barDoing(s) {
    return itemRunning(s.kind, s.kind === "copy" ? s.direction : "")
}

function barWait(reason) {
    switch (reason) {
    case "network":
        //% "waiting for network"
        return qsTrId("lautta-bar-wait-network")
    case "volume":
        //% "waiting for card or drive"
        return qsTrId("lautta-bar-wait-volume")
    case "bridge":
        //% "waiting for connection"
        return qsTrId("lautta-bar-wait-bridge")
    default:
        //% "waiting"
        return qsTrId("lautta-bar-wait")
    }
}

function barStatus(mode, s, reason, eta) {
    switch (mode) {
    case "question":
        //% "needs an answer"
        return qsTrId("lautta-bar-question")
    case "waiting":
        return barWait(reason)
    case "paused":
        //% "paused"
        return qsTrId("lautta-bar-paused")
    case "failed":
        return s.itemsDone > 0 && s.itemsFailed > 0
            //% "%n items failed"
            ? qsTrId("lautta-bar-items-failed", s.itemsFailed)
            //% "failed"
            : qsTrId("lautta-bar-failed")
    default:
        return eta > 0 ? timeLeft(eta) : ""
    }
}

function barText(mode, s, count, reason, eta) {
    if (mode === "failed" && count > 1)
        //% "%n tasks failed"
        return qsTrId("lautta-bar-tasks-failed", count)
    var what = mode !== "question" && count > 1
        //% "%n tasks"
        ? qsTrId("lautta-bar-tasks", count)
        : barDoing(s)
    var status = barStatus(mode, s, reason, eta)
    //% "%1: %2"
    return status.length > 0 ? Args.fill(qsTrId("lautta-bar-status"), what, status) : what
}

function refused(level, place) {
    switch (level) {
    case "read":
        //% "Lautta may now only read on %1"
        return qsTrId("lautta-xfr-refused-read").arg(place)
    case "read-add":
        //% "Lautta may now only read and add on %1"
        return qsTrId("lautta-xfr-refused-read-add").arg(place)
    default:
        //% "Lautta may now only add on %1"
        return qsTrId("lautta-xfr-refused-add").arg(place)
    }
}
