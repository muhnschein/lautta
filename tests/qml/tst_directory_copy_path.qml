// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "../../qml/components/directory/ContextActions.js" as Actions
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: window
    property bool reachedEnd

    readonly property string base: "lautta://user-documents/CopyPath/"
    readonly property string file: base + "a%20b.md"
    property string archiveRoot
    property var folderPage

    ViewerTools { id: tools }

    DirectoryModel { id: documents; uri: "lautta://user-documents/" }
    DirectoryModel { id: here }

    Connections {
        target: Transfers
        onLanded: {
            var zip = JSON.parse(urisJson)[0]
            if (/\.zip$/.test(zip))
                Operations.openArchive(zip, "")
        }
    }

    Connections {
        target: Operations
        onArchiveOpened: window.archiveRoot = rootUri
    }

    Component {
        id: pageComponent

        DirectoryPage { }
    }

    function listed(model, name, kind) {
        var looks = 0
        model.refresh()
        return Check.waitFor(tools.pump, function () {
            if (++looks % 40 === 0)
                model.refresh()
            return !model.loading && model.nameKind(name) === kind
        }, JSON.stringify(name) + " to be a '" + kind + "' in " + model.uri)
    }

    function noticesOf(item) {
        var out = []
        var parts = item.resources || []
        for (var i = 0; i < parts.length; ++i) {
            if (parts[i].show !== undefined && parts[i].text !== undefined)
                out.push(parts[i])
        }
        return out
    }

    function folderView() {
        var views = Find.all(pageStack.currentPage, function (x) { return x.runSelectionAction !== undefined })
        return views.length === 1 ? views[0] : null
    }

    function layOut() {
        var views = Find.lists(window.contentItem)
        for (var i = 0; i < views.length; ++i)
            views[i].forceLayout()
    }

    function rowOf(uri) {
        layOut()
        var rows = Find.all(window.contentItem, function (x) {
            return x.openMenu !== undefined && x.info !== undefined && x.info.uri === uri
        })
        return rows.length > 0 ? rows[0] : null
    }

    function moreIds(view) {
        Check.waitFor(tools.pump, function () { return view.moreActionsPage && pageStack.currentPage === view.moreActionsPage && !pageStack.busy },
                "the More actions page")
        return view.moreActionsPage.actions.map(function (a) { return a.id })
    }

    function tapMore(view, id) {
        Find.all(view.moreActionsPage, function (x) { return x.positionViewAtEnd !== undefined }).forEach(function (v) {
            v.positionViewAtEnd()
        })
        layOut()
        var rows = Find.all(view.moreActionsPage, function (x) {
            return x.objectName === "moreRow" && Find.all(x, function (y) {
                return y.truncationMode !== undefined && y.text === Actions.text(id, { "pathKind": "local" })
            }).length > 0
        })
        if (Check.that(rows.length === 1, "one row for " + id + ": " + rows.length))
            rows[0].clicked(null)
    }

    function contextMore(uri) {
        var menu
        Check.waitFor(tools.pump, function () {
            var row = rowOf(uri)
            menu = row ? row.openMenu() : null
            return menu
        }, "the context menu")
        Check.waitFor(tools.pump, function () { return menu._expanded }, "the menu opened")
        var items = Find.all(menu, function (x) {
            return x.hasOwnProperty("__silica_menuitem") && x.visible && x.text === Actions.text("more")
        })
        if (Check.that(items.length === 1, "one More actions entry: " + items.length))
            menu._activatedMenuItem(items[0])
    }

    function setUp() {
        documents.createFolder("CopyPath")
        listed(documents, "CopyPath", "folder")
        Check.that(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), file), "fixture a b.md")
        here.uri = base
        Check.waitFor(tools.pump, function () { return !here.loading && here.count === 1 }, "the folder")
        folderPage = pageStack.push(pageComponent, { "uri": base }, PageStackAction.Immediate)
        Check.waitFor(tools.pump, function () {
            var view = folderView()
            return view && !view.model.loading && view.model.count === 1
        }, "the folder open")
    }

    function checkCopy() {
        var view = folderView()
        Clipboard.text = ""
        contextMore(file)
        var ids = moreIds(view)
        Check.that(ids[ids.length - 1] === "copyPath", "More actions ends with Copy local path: " + JSON.stringify(ids))
        tapMore(view, "copyPath")
        Check.waitFor(tools.pump, function () { return pageStack.currentPage === folderPage && !pageStack.busy }, "the folder again")
        var copied = Clipboard.text
        Check.that(copied.charAt(0) === "/" && copied.slice(-"/Documents/CopyPath/a b.md".length) === "/Documents/CopyPath/a b.md",
               "the clipboard holds the file's real path: " + copied)
        var notices = noticesOf(view).filter(function (n) { return n.text === Actions.copiedText() })
        Check.that(notices.length === 1, "a notice says Copied: " + notices.length)
    }

    function checkArchive() {
        Operations.compress(JSON.stringify([file]), base, "pack", "zip", "")
        Check.waitFor(tools.pump, function () { return window.archiveRoot.length > 0 }, "the archive")
        pageStack.push(pageComponent, { "uri": window.archiveRoot }, PageStackAction.Immediate)
        var view
        Check.waitFor(tools.pump, function () {
            view = folderView()
            return view && view.uri === window.archiveRoot && !view.model.loading && view.model.count > 0
        }, "the archive open")
        view.moreActions({ "uri": view.model.uriAt(0), "isDir": false })
        var ids = moreIds(view)
        Check.that(ids.length > 0 && ids.indexOf("copyPath") < 0, "no Copy local path inside an archive: " + JSON.stringify(ids))
        pageStack.pop(folderPage, PageStackAction.Immediate)
    }

    Component.onCompleted: {
        setUp()
        checkCopy()
        checkArchive()
        reachedEnd = true
    }
}
