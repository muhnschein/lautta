// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import QtQml 2.2
import Lautta 1.0

Item {
    id: test

    readonly property string docs: "lautta://user-documents/"
    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property bool removed
    property int trashed: -1
    property var photo
    property var paper
    property var note

    ViewerTools { id: tools }

    TrashModel { id: trash }

    Instantiator {
        id: rows

        model: trash
        delegate: QtObject {
            readonly property string title: name
            readonly property int key: trashId
            readonly property string thumb: thumbnailSource
            readonly property string mime: mimeType
            readonly property string group: dateGroup
        }
    }

    function fail(what) {
        console.error("FAILED: " + what)
        finish()
    }

    function finish() {
        App.setSetting("thumbnails_local", JSON.stringify(true))
        for (var i = 0; i < rows.count; ++i) {
            var row = rows.objectAt(i)
            if (row.title === "trash-roles.jpg" || row.title === "trash-roles.pdf" || row.title === "trash-roles.md")
                trash.remove(row.key)
        }
        scenarioRunning = false
    }

    function rowNamed(title) {
        for (var i = 0; i < rows.count; ++i) {
            if (rows.objectAt(i).title === title)
                return rows.objectAt(i)
        }
        return undefined
    }

    function next() {
        step++
        waited = 0
    }

    Component.onCompleted: {
        Operations.removed.connect(function(urisJson) {
            test.trashed = JSON.parse(urisJson).length
            test.removed = true
        })
        Operations.failed.connect(function(kind) { test.fail("the delete failed: " + kind) })
    }

    Timer {
        interval: 50
        repeat: true
        running: test.scenarioRunning
        onTriggered: {
            test.waited++
            if (test.waited > 400)
                return test.fail("step " + test.step + " timed out")
            switch (test.step) {
            case 0:
                if (!tools.installFixture(Qt.resolvedUrl("fixtures/photo.jpg"), test.docs + "trash-roles.jpg")
                        || !tools.installFixture(Qt.resolvedUrl("fixtures/two-pages.pdf"), test.docs + "trash-roles.pdf")
                        || !tools.installFixture(Qt.resolvedUrl("fixtures/doc.md"), test.docs + "trash-roles.md"))
                    return test.fail("fixtures not installed")
                if (App.locationName(test.docs) !== "Documents")
                    return test.fail("Documents is no location: " + App.locationName(test.docs))
                Operations.remove(JSON.stringify([test.docs + "trash-roles.jpg", test.docs + "trash-roles.pdf",
                                                  test.docs + "trash-roles.md"]))
                test.next()
                break
            case 1:
                if (!test.removed)
                    break
                if (test.trashed !== 3)
                    return test.fail("the delete says what went to the Trash: " + test.trashed)
                trash.reload()
                test.next()
                break
            case 2:
                test.photo = test.rowNamed("trash-roles.jpg")
                test.paper = test.rowNamed("trash-roles.pdf")
                test.note = test.rowNamed("trash-roles.md")
                if (!test.photo || !test.paper || !test.note)
                    break
                if (test.photo.group !== "today")
                    return test.fail("an item deleted now is in today's section: " + test.photo.group)
                if (test.photo.mime !== "image/jpeg")
                    return test.fail("the image's type: " + test.photo.mime)
                if (test.photo.thumb.indexOf("file://") !== 0 || test.photo.thumb.indexOf("trash-roles") >= 0)
                    return test.fail("the image's thumbnail is its stored copy: " + test.photo.thumb)
                if (test.paper.mime !== "application/pdf")
                    return test.fail("the PDF's type: " + test.paper.mime)
                if (test.paper.thumb.indexOf("file://") !== 0 || test.paper.thumb.indexOf("trash-roles") >= 0
                        || test.paper.thumb === test.photo.thumb)
                    return test.fail("the PDF's thumbnail is its stored copy: " + test.paper.thumb)
                if (test.note.mime !== "text/markdown" || test.note.thumb !== "")
                    return test.fail("a text file has a type and no thumbnail: " + test.note.mime + ", " + test.note.thumb)
                if (!App.setSetting("thumbnails_local", JSON.stringify(false)))
                    return test.fail("thumbnails_local not set")
                trash.reload()
                test.next()
                break
            case 3:
                var again = test.rowNamed("trash-roles.jpg")
                var paperAgain = test.rowNamed("trash-roles.pdf")
                if (!again || again.thumb !== "" || !paperAgain || paperAgain.thumb !== "")
                    break
                if (again.mime !== "image/jpeg" || paperAgain.mime !== "application/pdf")
                    return test.fail("the types stay with thumbnails off: " + again.mime + ", " + paperAgain.mime)
                test.reachedEnd = true
                test.finish()
                break
            }
        }
    }
}
