// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "wait.js" as Wait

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

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function waitFor(done, what) {
        Wait.until(tools.pump, done)
        return expect(done(), "timed out waiting for " + what)
    }

    function findAll(item, pred, out, seen) {
        seen = seen || []
        if (!item || seen.indexOf(item) >= 0)
            return out
        seen.push(item)
        if (pred(item))
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            findAll(kids[i], pred, out, seen)
        if (item.contentItem)
            findAll(item.contentItem, pred, out, seen)
        return out
    }

    function listed(model, name, kind) {
        var looks = 0
        model.refresh()
        return waitFor(function () {
            if (++looks % 40 === 0)
                model.refresh()
            return !model.loading && model.nameKind(name) === kind
        }, JSON.stringify(name) + " to be a '" + kind + "' in " + model.uri)
    }

    function viewOf(page) {
        var views = findAll(page, function (x) { return x.runSelectionAction !== undefined }, [])
        return views.length === 1 ? views[0] : null
    }

    function shown(page) {
        var view = viewOf(page)
        return view !== null && !view.model.loading && view.model.count > 0
    }

    function busyShown(page) {
        return findAll(page, function (x) { return x.size === BusyIndicatorSize.Large && x.running === true }, []).length === 1
    }

    function lockedPage() {
        return !pageStack.busy && pageStack.currentPage.wrong !== undefined ? pageStack.currentPage : null
    }

    function openPage(source) {
        return pageStack.push(pageComponent, { "archiveSource": source }, PageStackAction.Immediate)
    }

    function leave(page) {
        pageStack.pop(pageStack.previousPage(page), PageStackAction.Immediate)
        waitFor(function () { return !pageStack.busy && pageStack.depth === 1 }, "back to the first page")
    }

    function setUp() {
        documents.createFolder("ArchiveOpening")
        listed(documents, "ArchiveOpening", "folder")
        here.uri = base
        here.createFolder("Inner")
        listed(here, "Inner", "folder")
        expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + "Inner/a.md"), "fixture a.md")
        Operations.compress(JSON.stringify([base + "Inner"]), base, "pack", "zip", "")
        waitFor(function () { return window.made["pack.zip"] !== undefined }, "pack.zip")
        Operations.compress(JSON.stringify([base + "Inner"]), base, "locked", "zip", "pw")
        waitFor(function () { return window.made["locked.zip"] !== undefined }, "locked.zip")
    }

    function checkOpensAtOnceWithItsBusyState() {
        var page = openPage(window.made["pack.zip"])
        expect(pageStack.currentPage === page && page.opening, "the page is there while the file opens")
        expect(page.coverTitle === "pack.zip", "it is named after the file: " + page.coverTitle)
        expect(busyShown(page), "it shows it is busy")
        if (!waitFor(function () { return shown(page) }, "the compressed file's folder"))
            return
        expect(Operations.isArchive(page.uri), "the page shows the opened file: " + page.uri)
        expect(!busyShown(page), "busy no more")
        leave(page)
    }

    function fillPassword(dialog, text) {
        var fields = findAll(dialog, function (x) { return x.echoMode !== undefined && x.label !== undefined }, [])
        if (expect(fields.length === 1, "one password field: " + fields.length))
            fields[0].text = text
    }

    function checkLockedAsksOnItsPage() {
        var page = openPage(window.made["locked.zip"])
        if (!waitFor(lockedPage, "the password page"))
            return
        var dialog = lockedPage()
        expect(!dialog.wrong, "first ask")
        fillPassword(dialog, "pw")
        dialog.accept()
        if (!waitFor(function () { return !pageStack.busy && pageStack.currentPage === page && shown(page) },
                     "the locked file's folder on the same page"))
            return
        var root = page.uri
        expect(Operations.isArchive(root), "the page shows the opened file: " + root)
        leave(page)
        waitFor(function () { return !Operations.isArchive(root) }, "the locked file to close with its page")
    }

    function checkDeclinedPasswordLeaves() {
        var page = openPage(window.made["locked.zip"])
        if (!waitFor(lockedPage, "the password page"))
            return
        lockedPage().reject()
        waitFor(function () { return !pageStack.busy && pageStack.depth === 1 }, "the page to close with the password page")
    }

    function checkFailureLeaves() {
        openPage(base + "missing.zip")
        waitFor(function () { return !pageStack.busy && pageStack.depth === 1 }, "a file that can't open to close its page")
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
