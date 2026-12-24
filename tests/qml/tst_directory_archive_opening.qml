// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: window
    property bool reachedEnd

    readonly property string base: "lautta://user-documents/ArchiveOpening/"
    property var made: ({})

    initialPage: Component {
        Page { }
    }

    ViewerTools { id: tools }

    DirectoryModel { id: documents; uri: "lautta://user-documents/" }
    DirectoryModel { id: here }

    Connections {
        target: Transfers
        onLanded: {
            var zip = JSON.parse(urisJson)[0]
            if (/\.zip$/.test(zip))
                window.made[zip.replace(/^.*\//, "")] = zip
        }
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

    function viewOf(page) {
        var views = Find.all(page, function (x) { return x.runSelectionAction !== undefined })
        return views.length === 1 ? views[0] : null
    }

    function shown(page) {
        var view = viewOf(page)
        return view !== null && !view.model.loading && view.model.count > 0
    }

    function busyShown(page) {
        return Find.all(page, function (x) { return x.size === BusyIndicatorSize.Large && x.running === true }).length === 1
    }

    function lockedPage() {
        return !pageStack.busy && pageStack.currentPage.wrong !== undefined ? pageStack.currentPage : null
    }

    function openPage(source) {
        return pageStack.push(pageComponent, { "archiveSource": source }, PageStackAction.Immediate)
    }

    function leave(page) {
        pageStack.pop(pageStack.previousPage(page), PageStackAction.Immediate)
        Check.waitFor(tools.pump, function () { return !pageStack.busy && pageStack.depth === 1 }, "back to the first page")
    }

    function setUp() {
        documents.createFolder("ArchiveOpening")
        listed(documents, "ArchiveOpening", "folder")
        here.uri = base
        here.createFolder("Inner")
        listed(here, "Inner", "folder")
        Check.that(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + "Inner/a.md"), "fixture a.md")
        Operations.compress(JSON.stringify([base + "Inner"]), base, "pack", "zip", "")
        Check.waitFor(tools.pump, function () { return window.made["pack.zip"] !== undefined }, "pack.zip")
        Operations.compress(JSON.stringify([base + "Inner"]), base, "locked", "zip", "pw")
        Check.waitFor(tools.pump, function () { return window.made["locked.zip"] !== undefined }, "locked.zip")
    }

    function checkOpensAtOnceWithItsBusyState() {
        var page = openPage(window.made["pack.zip"])
        Check.that(pageStack.currentPage === page && page.opening, "the page is there while the file opens")
        Check.that(page.coverTitle === "pack.zip", "it is named after the file: " + page.coverTitle)
        Check.that(busyShown(page), "it shows it is busy")
        if (!Check.waitFor(tools.pump, function () { return shown(page) }, "the compressed file's folder"))
            return
        Check.that(Operations.isArchive(page.uri), "the page shows the opened file: " + page.uri)
        Check.that(!busyShown(page), "busy no more")
        leave(page)
    }

    function fillPassword(dialog, text) {
        var fields = Find.all(dialog, function (x) { return x.echoMode !== undefined && x.label !== undefined })
        if (Check.that(fields.length === 1, "one password field: " + fields.length))
            fields[0].text = text
    }

    function checkLockedAsksOnItsPage() {
        var page = openPage(window.made["locked.zip"])
        if (!Check.waitFor(tools.pump, lockedPage, "the password page"))
            return
        var dialog = lockedPage()
        Check.that(!dialog.wrong, "first ask")
        fillPassword(dialog, "pw")
        dialog.accept()
        if (!Check.waitFor(tools.pump, function () { return !pageStack.busy && pageStack.currentPage === page && shown(page) },
                     "the locked file's folder on the same page"))
            return
        var root = page.uri
        Check.that(Operations.isArchive(root), "the page shows the opened file: " + root)
        leave(page)
        Check.waitFor(tools.pump, function () { return !Operations.isArchive(root) }, "the locked file to close with its page")
    }

    function checkDeclinedPasswordLeaves() {
        var page = openPage(window.made["locked.zip"])
        if (!Check.waitFor(tools.pump, lockedPage, "the password page"))
            return
        lockedPage().reject()
        Check.waitFor(tools.pump, function () { return !pageStack.busy && pageStack.depth === 1 }, "the page to close with the password page")
    }

    function checkFailureLeaves() {
        openPage(base + "missing.zip")
        Check.waitFor(tools.pump, function () { return !pageStack.busy && pageStack.depth === 1 }, "a file that can't open to close its page")
    }

    Component.onCompleted: {
        setUp()
        checkOpensAtOnceWithItsBusyState()
        checkLockedAsksOnItsPage()
        checkDeclinedPasswordLeaves()
        checkFailureLeaves()
        reachedEnd = true
    }
}
