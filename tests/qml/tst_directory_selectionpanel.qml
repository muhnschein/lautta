// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components"
import "../../qml/components/home"
import "../../qml/components/directory"
import "../../qml/components/operations"
import "../../qml/components/search"
import "../../qml/components/transfers"
import "../../qml/components/FileIcons.js" as FileIcons
import "../../qml/pages"
import "wait.js" as Wait

ApplicationWindow {
    id: win
    property bool reachedEnd

    readonly property string base: "lautta://user-documents/SelectionPanel/"
    property var view: pageStack.depth > 0 && pageStack.currentPage.view ? pageStack.currentPage.view : null

    ViewerTools { id: tools }

    DirectoryModel {
        id: documents
        uri: "lautta://user-documents/"
    }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function same(a, b, what) {
        return expect(JSON.stringify(a) === JSON.stringify(b), what + ": " + JSON.stringify(a) + " != " + JSON.stringify(b))
    }

    function findAll(item, pred, out, seen) {
        out = out || []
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

    function named(item, name) {
        return findAll(item, function (x) { return x.objectName === name })
    }

    function expectOpaque(bar, what) {
        var grounds = named(bar, "barBackground")
        if (!expect(grounds.length === 1, what + " has the opaque backdrop: " + grounds.length))
            return
        var ground = grounds[0]
        expect(ground.color.a === 1, what + ": its backdrop's alpha is 1: " + ground.color.a)
        expect(ground.visible || !bar.visible, what + ": the backdrop shows with the bar")
        expect(ground.width >= bar.width - 1 && ground.height >= bar.height - 1,
               what + ": the backdrop covers the bar: " + ground.width + "x" + ground.height)
        for (var item = ground; item && item !== bar; item = item.parent)
            expect(item.opacity === 1, what + ": nothing over the backdrop is translucent: " + item)
    }

    function waitFor(done, what) {
        Wait.until(tools.pump, done)
        return expect(done(), "timed out waiting for " + what)
    }

    function shown(bar) {
        return bar.open && Math.abs(bar.visibleSize - bar.height) < 1
    }

    function gone(bar) {
        return !bar.open && bar.visibleSize === 0
    }

    function onPage(pred) {
        return !pageStack.busy && pred(pageStack.currentPage)
    }

    function panel(prop) {
        var kids = view.children
        for (var i = 0; i < kids.length; ++i) {
            if (kids[i].dock !== undefined && kids[i][prop] !== undefined)
                return kids[i]
        }
        return null
    }

    function panelButton(sel, text) {
        var found = findAll(sel, function (x) { return x.description === text && x.icon !== undefined })
        return found.length === 1 ? found[0] : null
    }

    function pageRows(page) {
        findAll(page, function (x) { return x.forceLayout !== undefined }).forEach(function (v) { v.forceLayout() })
        var rows = named(page, "moreRow").sort(function (a, b) { return a.y - b.y })
        return rows.map(function (row) {
            return {
                "text": findAll(row, function (x) { return x.truncationMode !== undefined })[0].text,
                "icon": String(findAll(row, function (x) { return x.sourceSize !== undefined })[0].source),
                "row": row
            }
        })
    }

    function glyph(kind) {
        return FileIcons.source(FileIcons.glyph(kind, false, Theme.iconSizeMedium), Theme.pixelRatio)
    }

    function pageTitle(page) {
        var headers = findAll(page, function (x) { return x.extraContent !== undefined && x.title !== undefined })
        return headers.length === 1 ? headers[0].title : "no single header: " + headers.length
    }

    function openMore(sel, uris) {
        var folderView = view
        folderView.startSelection()
        uris.forEach(function (uri) { folderView.model.toggle(uri) })
        if (!waitFor(function () { return shown(sel) && panelButton(sel, qsTrId("lautta-dir-act-more")) !== null },
                     "the panel's More actions button"))
            return null
        panelButton(sel, qsTrId("lautta-dir-act-more")).clicked(null)
        if (!waitFor(function () { return onPage(function (p) { return p.selection === true && p.actions !== undefined }) },
                     "More actions to open the selection's page"))
            return null
        var page = pageStack.currentPage
        expect(folderView.selecting, "opening the page keeps the selection")
        return page
    }

    function closeDialog(depth, what) {
        expect(pageStack.depth === depth, what + ": the dialog took the page's place: depth " + pageStack.depth)
        pageStack.pop(null, PageStackAction.Immediate)
        waitFor(function () { return !pageStack.busy && view !== null && !view.selecting }, what + " to end selection")
    }

    function checkSelectionPanel() {
        var sel = panel("buttons")
        view.startSelection()
        view.model.toggle(base + "a.md")
        waitFor(function () { return shown(sel) && sel.buttons.length === 6 }, "the selection panel")
        expectOpaque(sel, "selection panel")
        same(sel.buttons.map(function (b) { return b.id }), ["share", "copy", "cut", "delete", "more", "done"],
             "the long-press menu's order, More actions, then leaving")
        var buttons = findAll(sel, function (x) { return x.description !== undefined && x.icon !== undefined })
        same(buttons.map(function (b) { return b.icon }),
             ["image://theme/icon-m-share", "dir-copy", "dir-cut", "image://theme/icon-m-delete",
              "more", "image://theme/icon-m-dismiss"], "the panel's icons")
        expect(buttons.every(function (b) { return Math.abs(b.width - sel.width / 6) < 1 }),
               "the icons share the width evenly")
        same(buttons.map(function (b) { return named(b, "dockKey")[0].visible }),
             [false, false, false, false, false, true], "only Stop selecting sits on a key")
        same(String(named(buttons[5], "dockKey")[0].color),
             String(Theme.rgba(Theme.highlightBackgroundColor, Theme.highlightBackgroundOpacity)),
             "the key is the ambience's highlight background")
        same(findAll(buttons[5], function (x) { return x.themed !== undefined })[0].highlighted, true,
             "Stop selecting shows in the highlight colour")
        var menus = findAll(sel, function (x) { return x._activationPermitted !== undefined || x.hasOwnProperty("__silica_menuitem") })
        expect(menus.length === 0, "one item: no push-up menu on the panel: " + menus.length)
        view.endSelection()
        waitFor(function () { return gone(sel) }, "the panel to leave")
    }

    function ids(buttons) {
        return buttons.map(function (b) { return b.id })
    }

    function drawn(sel) {
        return findAll(sel, function (x) { return x.description !== undefined && x.icon !== undefined })
            .map(function (b) { return b.description })
    }

    function checkLeavingKeepsButtons(sel) {
        var full = ["share", "copy", "cut", "delete", "more", "done"]
        view.startSelection()
        waitFor(function () { return shown(sel) }, "the panel")
        same(ids(sel.buttons), ["done"], "waiting for the first item: just Stop selecting")
        view.model.toggle(base + "a.md")
        waitFor(function () { return String(ids(sel.buttons)) === String(full) }, "the buttons for one item")
        var before = drawn(sel)
        panelButton(sel, qsTrId("lautta-dir-sel-done")).clicked(null)
        expect(!view.selecting && view.model.selectedCount === 0, "Stop selecting ends it")
        expect(sel.visibleSize > 0, "the panel is still on screen as it leaves")
        var step = 0
        Wait.until(tools.pump, function () {
            if (step > 0 && sel.visibleSize <= 0)
                return true
            same(ids(sel.buttons), full, "fading out after Stop selecting, step " + step)
            same(drawn(sel), before, "and it draws them, step " + step)
            ++step
            return false
        })
        waitFor(function () { return gone(sel) }, "the panel to leave")

        view.startSelection()
        view.model.toggle(base + "a.md")
        waitFor(function () { return shown(sel) && String(ids(sel.buttons)) === String(full) }, "the buttons when selecting again")
        view.model.toggle(base + "a.md")
        expect(!view.selecting, "deselecting the last item ends selection")
        same(ids(sel.buttons), full, "the buttons stay as the panel leaves after the last item")
        same(drawn(sel), before, "and it draws them")
        waitFor(function () { return gone(sel) }, "the panel to leave")

        view.startSelection()
        waitFor(function () { return shown(sel) }, "the panel")
        same(ids(sel.buttons), ["done"], "waiting again: just Stop selecting")
        view.endSelection()
        waitFor(function () { return gone(sel) }, "the panel to leave")
    }

    function checkMoreOfOne(sel, favourite) {
        var page = openMore(sel, [base + "a.md"])
        if (!page)
            return
        same(pageTitle(page), "a.md", "the header names the one item")
        same(page.actions.map(function (a) { return [a.text, a.icon] }),
             [[qsTrId("lautta-dir-act-rename"), "image://theme/icon-m-edit"],
              [qsTrId(favourite ? "lautta-dir-act-edit-favourite" : "lautta-dir-act-favourite"), "image://theme/icon-m-favorite"],
              [qsTrId("lautta-dir-act-compress"), "file-archive"],
              [qsTrId("lautta-dir-act-checksums"), "checksum"],
              [qsTrId("lautta-dir-act-move-new-folder"), "file-folder"],
              [qsTrId("lautta-dir-act-copy-local-path"), "image://theme/icon-m-clipboard"]],
             "one item: Rename, Add to (or, once added, Edit) favourites, Compress, Checksums, Move to new folder, Copy local path, each with its icon")
        pageStack.pop(null, PageStackAction.Immediate)
        waitFor(function () { return !pageStack.busy && view !== null }, "the folder again")
        expect(view.selecting && view.model.selectedCount === 1, "leaving the page keeps the selection")

        page = openMore(sel, [])
        if (!page)
            return
        pageRows(page)[0].row.clicked(null)
        waitFor(function () { return onPage(function (p) { return p.newName !== undefined }) }, "the rename dialog")
        var dialog = pageStack.currentPage
        expect(dialog.newName !== undefined && dialog.uri === base + "a.md" && dialog.isDir === false,
               "Rename opens the rename dialog for the selected file")
        closeDialog(2, "Rename")

        page = openMore(sel, [base + "a.md"])
        if (!page)
            return
        pageRows(page)[1].row.clicked(null)
        waitFor(function () { return onPage(function (p) { return p.added !== undefined }) }, "the favourite page")
        var favourite = pageStack.currentPage
        expect(favourite.added !== undefined && favourite.uri === base + "a.md" && favourite.isDir === false,
               "Add to favourites opens the favourite page for the selected file")
        closeDialog(2, "Add to favourites")
    }

    function checkMoreOfSeveral(sel) {
        var folderView = view
        folderView.startSelection()
        folderView.model.selectAll()
        var page = openMore(sel, [])
        if (!page)
            return
        same(pageTitle(page), qsTrId("lautta-dir-selected", 3), "the header counts the selected items")
        same(pageRows(page).map(function (r) { return [r.text, r.icon] }),
             [[qsTrId("lautta-dir-act-compress"), glyph("archive")],
              [qsTrId("lautta-dir-act-move-new-folder"), glyph("folder")]],
             "several items: Compress and Move to new folder, the app's glyphs")
        folderView.endSelection()
        waitFor(function () { return gone(sel) }, "the panel to leave")
        same(pageTitle(page), qsTrId("lautta-dir-selected", 3), "the header keeps its count when selection ends")
        same(pageRows(page).length, 2, "the rows stay when selection ends")
        pageStack.pop(null, PageStackAction.Immediate)
        waitFor(function () { return !pageStack.busy && view !== null }, "the folder again")

        folderView.model.selectAll()
        page = openMore(sel, [])
        if (!page)
            return
        pageRows(page)[0].row.clicked(null)
        waitFor(function () { return onPage(function (p) { return p.formats !== undefined }) }, "the compress dialog")
        var dialog = pageStack.currentPage
        expect(dialog.formats !== undefined, "Compress opens the compress dialog")
        same(dialog.uris.slice().sort(), [base + "a.md", base + "b.md", base + "c.tar.gz"], "for every selected item")
        closeDialog(2, "Compress")
    }

    function noticeOf(item) {
        var found = null
        for (var i = 0; i < item.resources.length; ++i) {
            var part = item.resources[i]
            if (part.show !== undefined && part.verticalOffset !== undefined)
                found = part
        }
        return found
    }

    function checkCopyAndCutSayHowToPaste() {
        var notice = noticeOf(view)
        if (!expect(notice, "the folder has its notice"))
            return
        var offset = 1
        function noteOffset() { offset = notice.verticalOffset }
        notice.textChanged.connect(noteOffset)
        var actions = [["copy", "lautta-dir-clip-copied"], ["cut", "lautta-dir-clip-cut"]]
        actions.forEach(function (action) {
            notice.text = ""
            view.model.toggle(base + "a.md")
            view.model.toggle(base + "b.md")
            view.startSelection()
            same(notice.verticalOffset, -Theme.itemSizeLarge, "a notice stays above the selection panel")
            view.runSelectionAction(action[0])
            same(notice.text, qsTrId("lautta-dir-clip-hint").arg(qsTrId(action[1], 2)), action[0] + " says how to paste")
            expect(!view.selecting, action[0] + " ends the selection")
            same(offset, 0, "and the notice sits at the bottom, no bar is there")
            same([App.clipboardCount, App.clipboardCut], [2, action[0] === "cut"], action[0] + " fills the clipboard")
            same(findAll(view, function (x) { return x.dock !== undefined && x.open }).length, 0, "no bar for the clipboard")
        })
        notice.textChanged.disconnect(noteOffset)
        App.clearClipboard()
    }

    function checkOtherBars() {
        expectOpaque(activityBar, "activity bar")
        pageStack.push(Qt.resolvedUrl("../../qml/pages/SearchPage.qml"), {}, PageStackAction.Immediate)
        var searchPanels = findAll(pageStack.currentPage, function (x) { return x.dock !== undefined })
        if (expect(searchPanels.length === 2, "the search page has its progress and selection bars"))
            searchPanels.forEach(function (bar) { expectOpaque(bar, "search bar " + bar.objectName) })
    }

    function checkNoShareForFolders(sel) {
        view.model.createFolder("sub")
        if (!waitFor(function () { return view.model.indexOf(base + "sub") >= 0 }, "the subfolder"))
            return
        view.startSelection()
        view.model.toggle(base + "sub")
        waitFor(function () { return shown(sel) && sel.buttons.length > 1 }, "the buttons for a folder")
        same(ids(sel.buttons), ["copy", "cut", "delete", "more", "done"], "a folder picked: no Share")
        view.model.toggle(base + "a.md")
        waitFor(function () { return view.model.selectedCount === 2 }, "a file picked too")
        same(ids(sel.buttons), ["copy", "cut", "delete", "more", "done"], "a file and a folder: still no Share")
        view.model.toggle(base + "sub")
        waitFor(function () { return ids(sel.buttons)[0] === "share" }, "Share back with only files picked")
        same(ids(sel.buttons), ["share", "copy", "cut", "delete", "more", "done"], "only files: Share")
        view.endSelection()
        waitFor(function () { return gone(sel) }, "the panel to leave")
    }

    function checkArchiveIcons() {
        findAll(view, function (x) { return x.forceLayout !== undefined }).forEach(function (v) { v.forceLayout() })
        var rows = findAll(view, function (x) { return x.category === "archive" && x.thumbnailReady !== undefined })
        var archive = glyph("archive")
        if (expect(rows.length === 1, "the archive's row has a file icon"))
            same(String(findAll(rows[0], function (x) { return x.themed !== undefined })[0].source), archive,
                 "a folder shows archives with the archive glyph")
        same([String(named(fileIcon, "fileGlyph")[0].source), String(opIcon.source), String(resultIcon.source),
              String(itemIcon.source)], [archive, archive, archive, archive],
             "folders, operations, search and Recents show the same archive glyph")
    }

    Component.onCompleted: {
        documents.createFolder("SelectionPanel")
        waitFor(function () { return documents.indexOf(base.replace(/\/$/, "")) >= 0 }, "the folder")
        expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + "a.md"), "a.md")
        expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + "b.md"), "b.md")
        expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/data.bin"), base + "c.tar.gz"), "c.tar.gz")
        pageStack.push(pageComponent, {}, PageStackAction.Immediate)
        if (waitFor(function () { return view && !view.model.loading && view.model.count === 3 }, "the folder's files")) {
            checkSelectionPanel()
            var sel = panel("buttons")
            checkLeavingKeepsButtons(sel)
            checkMoreOfOne(sel, false)
            checkMoreOfSeveral(sel)
            App.setSetting("view_mode", JSON.stringify("grid"))
            if (waitFor(function () { return view.gridMode }, "the folder as a grid"))
                checkMoreOfOne(sel, true)
            App.setSetting("view_mode", JSON.stringify("list"))
            waitFor(function () { return !view.gridMode }, "the folder as a list")
            checkCopyAndCutSayHowToPaste()
            checkArchiveIcons()
            checkNoShareForFolders(sel)
        }
        checkOtherBars()
        reachedEnd = true
    }

    Item {
        width: 400
        height: 800

        ActivityBar { id: activityBar }
        FileIcon { id: fileIcon; category: "archive" }
        OpIcon { id: opIcon; category: "archive" }
        ResultIcon { id: resultIcon; category: "archive" }
        ItemIcon { id: itemIcon; name: "backup.tar.gz" }
    }

    Component {
        id: pageComponent

        Page {
            property alias view: folder

            DirectoryView {
                id: folder
                anchors.fill: parent
                uri: win.base
            }
        }
    }
}
