// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../../../qml/components/DeleteText.js" as DeleteText

QtObject {
    property bool reachedEnd
    function same(got, want, what) {
        var g = JSON.stringify(got)
        var w = JSON.stringify(want)
        if (g !== w)
            console.error("FAILED: " + what + ": " + g + ", not " + w)
    }

    function summary(lost, name, place, trashed) {
        return { "lost": lost, "name": name, "place": place, "trashed": trashed }
    }

    function line(id, n, args) {
        return { "id": id, "n": n, "args": args }
    }

    Component.onCompleted: {
        same(DeleteText.lines(summary(1, "b.txt", "NAS", 0)),
             [line("lautta-delete-permanent-one", -1, ["b.txt", "NAS"])], "one item")
        same(DeleteText.lines(summary(2, "", "NAS", 1)),
             [line("lautta-delete-permanent-many", 2, ["NAS"]), line("lautta-delete-permanent-rest-trash", 1, [])],
             "two lost from the server, one to Trash")
        same(DeleteText.lines(summary(1, "b.txt", "NAS", 3)),
             [line("lautta-delete-permanent-one", -1, ["b.txt", "NAS"]), line("lautta-delete-permanent-rest-trash", 3, [])],
             "the count of the Trash line is the trashed count")
        same(DeleteText.lines(summary(3, "", "", 0)), [line("lautta-delete-permanent-places", 3, [])],
             "several places name none")
        same(DeleteText.lines(summary(1, "b.txt", "", 0)), [line("lautta-delete-permanent-places", 1, [])],
             "an item whose place has no name is not said to go from nowhere")
        same(DeleteText.lines(summary(0, "", "", 2)), [line("lautta-delete-permanent-rest-trash", 2, [])],
             "nothing lost says only the Trash line")
        same(DeleteText.message(summary(3, "", "", 1)),
             "lautta-delete-permanent-places lautta-delete-permanent-rest-trash", "lines join with a space")

        var doc = "lautta://user-documents/Uni/thesis.odt"
        var down = "lautta://user-downloads/a.txt"
        var server = "lautta://nv-1/srv/photo.jpg"
        same(JSON.parse(Operations.deleteSummary(JSON.stringify([doc, server]), false)),
             summary(1, "photo.jpg", "", 1), "Operations counts what is lost")
        same(JSON.parse(Operations.deleteSummary(JSON.stringify([doc]), true)),
             summary(1, "thesis.odt", "Documents", 0), "for good, the Trash is passed over")
        same(DeleteText.trashFull(2), "lautta-delete-trash-full", "why it can't go to Trash")
        same(JSON.parse(Operations.deleteSummary("junk", false)), summary(0, "", "", 0), "junk is nothing")
        App.setSetting("recently_deleted", JSON.stringify(false))
        same(JSON.parse(Operations.deleteSummary(JSON.stringify([doc, down]), false)),
             summary(2, "", "", 0), "two places on this device")
        same(JSON.parse(Operations.deleteSummary(JSON.stringify([doc, doc]), false)),
             summary(2, "", "Documents", 0), "one place on this device")
        App.setSetting("recently_deleted", JSON.stringify(true))
        reachedEnd = true
    }
}
