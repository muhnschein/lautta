// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/dialogs"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: test
    property bool reachedEnd

    readonly property string base: "lautta://user-documents/CompressPage/"
    property string made
    property var asked: []
    property string opened

    ViewerTools { id: tools }

    DirectoryModel { id: documents; uri: "lautta://user-documents/" }

    Connections {
        target: Transfers
        onLanded: {
            var archive = JSON.parse(urisJson)[0]
            if (/\/notes\.(tar\.xz|7z)$/.test(archive))
                test.made = archive
        }
    }

    Connections {
        target: Operations
        onFailed: console.error("FAILED: " + kind + " " + message)
        onLocked: test.asked = test.asked.concat([action + (wrong ? " wrong" : "")])
        onArchiveOpened: test.opened = rootUri
    }

    Component {
        id: dialogComponent

        CompressDialog { }
    }

    initialPage: Component {
        Page { }
    }

    function rows(dialog) {
        return Find.named(dialog, "compressFormat")
    }

    function titleColour(row) {
        return Find.all(row, function (x) { return x.wrapMode !== undefined && x.text !== undefined })[0].color
    }

    function checkTwoItems() {
        var dialog = pageStack.push(dialogComponent, {
            "uris": [ "lautta://user-documents/a.txt", "lautta://user-documents/b.txt" ]
        }, PageStackAction.Immediate)
        Check.that(dialog.folderUri === "lautta://user-documents/", "the file goes next to the items: " + dialog.folderUri)
        Check.that(dialog.defaultName() === App.locationName("lautta://user-documents/"),
               "two items at a place's top are named after the place: " + dialog.defaultName())
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function checkDottedNames() {
        var name = function (item, isDir) {
            var dialog = pageStack.push(dialogComponent, { "uris": [ "lautta://user-documents/" + item ], "isDir": isDir },
                                        PageStackAction.Immediate)
            var proposed = dialog.defaultName()
            pageStack.pop(null, PageStackAction.Immediate)
            return proposed
        }
        Check.that(name("Fotos 24.12.2024", true) === "Fotos 24.12.2024", "a folder keeps its whole name")
        Check.that(name("Letter 24.12.txt", false) === "Letter 24.12", "a file loses its ending")
    }

    function checkFormats() {
        documents.createFolder("CompressPage")
        Check.waitFor(tools.pump, function () { return documents.indexOf(base.replace(/\/$/, "")) >= 0 }, "the folder")
        Check.that(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + "notes.md"), "fixture")
        var dialog = pageStack.push(dialogComponent, { "uris": [ base + "notes.md" ] }, PageStackAction.Immediate)
        var list = rows(dialog)
        Check.that(JSON.stringify(dialog.formats.map(function (f) { return f.id })) === JSON.stringify(["zip", "7z", "tar.xz", "tar.gz"]),
               "four formats")
        if (!Check.that(list.length === 4, "one row per format: " + list.length))
            return
        Check.that(dialog.format === "zip", "Zip by default: " + dialog.format)
        Check.that(dialog.defaultName() === "notes", "one item names the file: " + dialog.defaultName())
        Check.that(Qt.colorEqual(titleColour(list[0]), Theme.highlightColor), "the picked row stands out")
        Check.that(Qt.colorEqual(titleColour(list[2]), Theme.primaryColor), "the others do not")
        list[2].clicked(null)
        Check.that(dialog.format === "tar.xz", "a tap picks the format: " + dialog.format)
        Check.that(Qt.colorEqual(titleColour(list[2]), Theme.highlightColor) && Qt.colorEqual(titleColour(list[0]), Theme.primaryColor),
               "the highlight follows the pick")
        Check.that(dialog.canAccept, "a name and a folder: can accept")
        dialog.accept()
        Check.waitFor(tools.pump, function () { return test.made.length > 0 }, "the compressed file")
        Check.that(test.made === base + "notes.tar.xz", "made in the picked format beside the item: " + test.made)
    }

    function named(dialog, name) {
        return Find.named(dialog, name)[0]
    }

    function labelColour(field) {
        return Find.all(field, function (x) { return x.editor === field })[0].color
    }

    function checkPassword() {
        Check.waitFor(tools.pump, function () { return !pageStack.busy }, "the last page to close")
        var dialog = pageStack.push(dialogComponent, { "uris": [ base + "notes.md" ] }, PageStackAction.Immediate)
        var password = named(dialog, "compressPassword")
        var confirm = named(dialog, "compressConfirm")
        Check.that(password.visible && confirm.visible, "Zip takes a password")
        dialog.format = "tar.gz"
        Check.that(!password.visible && !confirm.visible && dialog.password === "", "tar takes none")
        dialog.format = "7z"
        Check.that(password.visible, "7z takes one")

        password.text = "summer2024"
        Check.that(dialog.weakPassword && password.label === qsTrId("lautta-compress-weak-password"),
               "a guessable password is called weak: " + password.label)
        Check.that(Qt.colorEqual(labelColour(password), Theme.presenceColor(Theme.PresenceAway)), "in orange")
        Check.that(dialog.zipLine === qsTrId("lautta-compress-zip-locked-line"), "a locked zip doesn't open everywhere")
        Check.that(!dialog.canAccept && !confirm.errorHighlight, "not confirmed yet: no error, no Compress")
        confirm.text = "summer2023"
        Check.that(!dialog.canAccept && confirm.errorHighlight && confirm.label === qsTrId("lautta-compress-passwords-differ"),
               "a different confirmation is said: " + confirm.label)
        confirm.text = "summer2024"
        Check.that(dialog.canAccept && !confirm.errorHighlight && confirm.label === qsTrId("lautta-compress-confirm-password"),
               "matching: Compress, even with a weak password")

        password.text = "correct horse battery staple"
        confirm.text = password.text
        Check.that(!dialog.weakPassword && password.label === qsTrId("lautta-compress-password"), "a strong one is no warning")
        Check.that(!Qt.colorEqual(labelColour(password), Theme.presenceColor(Theme.PresenceAway)), "and not orange")
        test.made = ""
        dialog.accept()
        Check.that(password.text === "" && confirm.text === "", "accepted: the page forgets the password")
        Check.waitFor(tools.pump, function () { return test.made.length > 0 }, "the locked file")
        if (!Check.that(test.made === base + "notes.7z", "locked 7z made: " + test.made))
            return
        Operations.openArchive(test.made, "")
        Check.waitFor(tools.pump, function () { return test.asked.length === 1 }, "the password question")
        Operations.openArchive(test.made, "correct horse battery staple")
        Check.waitFor(tools.pump, function () { return test.opened.length > 0 }, "the locked file to open")
        Check.that(JSON.stringify(test.asked) === JSON.stringify(["open"]), "asked once: " + JSON.stringify(test.asked))
    }

    Component.onCompleted: {
        checkTwoItems()
        checkDottedNames()
        checkFormats()
        checkPassword()
        reachedEnd = true
    }
}
