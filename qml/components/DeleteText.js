// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library
.import "Args.js" as Args

function lines(s) {
    var out = []
    if (s.lost === 1 && s.place.length > 0)
        out.push({ "id": "lautta-delete-permanent-one", "n": -1, "args": [s.name, s.place] })
    else if (s.lost > 1 && s.place.length > 0)
        out.push({ "id": "lautta-delete-permanent-many", "n": s.lost, "args": [s.place] })
    else if (s.lost > 0)
        out.push({ "id": "lautta-delete-permanent-places", "n": s.lost, "args": [] })
    if (s.trashed > 0)
        out.push({ "id": "lautta-delete-permanent-rest-trash", "n": s.trashed, "args": [] })
    return out
}

function text(line) {
    switch (line.id) {
    case "lautta-delete-permanent-one":
        //% "“%1” will be deleted from %2. This can't be undone."
        return Args.fill(qsTrId("lautta-delete-permanent-one"), line.args[0], line.args[1])
    case "lautta-delete-permanent-many":
        //% "%n items will be deleted from %1. This can't be undone."
        return qsTrId("lautta-delete-permanent-many", line.n).arg(line.args[0])
    case "lautta-delete-permanent-places":
        //% "%n items will be deleted. This can't be undone."
        return qsTrId("lautta-delete-permanent-places", line.n)
    default:
        //% "%n other items will be moved to Trash."
        return qsTrId("lautta-delete-permanent-rest-trash", line.n)
    }
}

function trashFull(count) {
    //% "There isn't enough space to move %n items to Trash."
    return qsTrId("lautta-delete-trash-full", count)
}

function notCopied(count) {
    //% "Kept %n items that weren't copied."
    return qsTrId("lautta-delete-not-copied", count)
}

function message(summary) {
    return lines(summary).map(text).join(" ")
}
