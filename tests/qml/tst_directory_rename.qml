// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/dialogs"
import "wait.js" as Wait
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: win
    property bool reachedEnd

    ViewerTools { id: tools }

    Component.onCompleted: {
        Check.that(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), "lautta://user-documents/taken.md"), "fixture installed")
        pageStack.push(dialogComponent, {}, PageStackAction.Immediate)
        var dialog = pageStack.currentPage
        var header = Find.all(dialog, function(x) { return x.defaultAcceptText !== undefined })
        var field = Find.all(dialog, function(x) { return x.errorHighlight !== undefined && x.visible })
        Check.that(header.length === 1 && field.length === 1, "one header and one field")
        if (header.length !== 1 || field.length !== 1)
            return
        var column = field[0].parent
        var shown = Find.all(column, function(x) { return x !== column && x.parent === column && x.visible && x.height > 0 })
        Check.that(shown.length === 2 && shown[0] === header[0] && shown[1] === field[0],
               "only the header and the name field: " + shown.length + " items")
        var title = header[0].title
        Check.that(title === "Rename" || title === "lautta-dir-rename-title", "titled Rename: " + title)
        Check.that(header[0].acceptText === header[0].defaultAcceptText, "Silica's accept text: " + header[0].acceptText)
        Check.that(header[0].cancelText === header[0].defaultCancelText, "Silica's cancel text: " + header[0].cancelText)
        Check.that(field[0].selectedText === "draft-v7", "selected without the extension: " + field[0].selectedText)
        Check.that(!field[0].errorHighlight && dialog.canAccept === false, "the old name is no error, nor a rename")
        field[0].text = "taken.md"
        Wait.until(tools.pump, function () { return dialog.taken })
        Check.that(field[0].errorHighlight && field[0].label !== field[0].placeholderText && !dialog.canAccept,
               "a taken name is an error in the label: " + field[0].label)
        field[0].text = "fresh.odt"
        Check.that(!field[0].errorHighlight && dialog.canAccept && dialog.newName === "fresh.odt", "a free name")
        reachedEnd = true
    }

    Component {
        id: dialogComponent
        RenameDialog {
            uri: "lautta://user-documents/draft-v7.odt"
        }
    }
}
