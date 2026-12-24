// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components/directory"
import "../../qml/pages"
import "wait.js" as Wait

ApplicationWindow {
    id: window

    property bool reachedEnd

    readonly property string base: "lautta://user-documents/MenuRoomForBars/"

    ViewerTools { id: tools }
    DirectoryModel { id: documents; uri: "lautta://user-documents/" }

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

    function setUp() {
        documents.createFolder("MenuRoomForBars")
        waitFor(function () {
            if (!documents.loading && documents.nameKind("MenuRoomForBars") !== "folder")
                documents.refresh()
            return !documents.loading && documents.nameKind("MenuRoomForBars") === "folder"
        }, "the test folder")
        expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + "doc.md"), "a file in it")
    }

    function openMenu(page, what, wanted) {
        var row = null
        waitFor(function () {
            var lists = findAll(page, function (x) { return x.positionViewAtEnd !== undefined && x.cacheBuffer !== undefined }, [])
            lists.forEach(function (x) { x.forceLayout() })
            row = findAll(page, function (x) { return x.openMenu !== undefined && x.menu && wanted(x) }, [])[0] || null
            return row !== null
        }, what + ": a row with a menu")
        var menu = row.openMenu()
        waitFor(function () { return menu._expanded }, what + ": the menu to open")
        return menu
    }

    function checkRoom(menu, expected, what) {
        waitFor(function () { return menu.VerticalAutoScroll.bottomMargin === expected },
                what + ": the open menu to keep " + expected + " free below it, now " + menu.VerticalAutoScroll.bottomMargin)
    }

    function closeMenu(menu, what) {
        menu.close()
        waitFor(function () { return !menu.parent }, what + ": the menu to close")
    }

    function checkFolder(page) {
        var menu = openMenu(page, "folder", function (x) { return true })
        checkRoom(menu, 0, "folder without a bar")
        expect(App.copy(JSON.stringify([base + "doc.md"])), "copy")
        checkRoom(menu, Theme.itemSizeLarge, "folder with the clipboard bar")
        App.clearClipboard()
        checkRoom(menu, 0, "folder once the clipboard is empty")
        leaveACopyAsking()
        checkRoom(menu, Theme.itemSizeLarge, "folder with the activity bar")
        endTheCopy()
        checkRoom(menu, 0, "folder once the copy is over")
        closeMenu(menu, "folder")
    }

    function checkHome(page, what, wanted) {
        var menu = openMenu(page, what, wanted)
        checkRoom(menu, 0, what + " without a bar")
        leaveACopyAsking()
        checkRoom(menu, Theme.itemSizeLarge, what + " with the activity bar")
        endTheCopy()
        checkRoom(menu, 0, what + " once the copy is over")
        closeMenu(menu, what)
    }

    function leaveACopyAsking() {
        var file = "menu-room-for-bars.md"
        expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), "lautta://user-documents/" + file)
               && tools.installFixture(Qt.resolvedUrl("host/fixtures/line.md"), "lautta://user-downloads/" + file), "fixtures")
        Transfers.queueCopy(JSON.stringify(["lautta://user-documents/" + file]), "lautta://user-downloads/")
        waitFor(function () { return Transfers.barMode === "question" }, "the activity bar")
    }

    function endTheCopy() {
        Transfers.cancel(Transfers.barTransferId)
        waitFor(function () { return Transfers.barMode === "hidden" }, "the activity bar to go")
    }

    Component.onCompleted: {
        App.setSetting("view_mode", JSON.stringify("list"))
        setUp()
        checkFolder(pageStack.push(folderPage, {}, PageStackAction.Immediate))
        var home = pageStack.push(homePage, {}, PageStackAction.Immediate)
        checkHome(home, "a favourite on Home", function (x) { return x.kind === "favourite" })
        checkHome(home, "the recents on Home", function (x) { return x.strip === true })
        reachedEnd = true
    }

    Component {
        id: folderPage

        Page {
            DirectoryView {
                width: parent.width
                height: 1000
                uri: window.base
            }
        }
    }

    Component {
        id: homePage

        HomePage {
            listModel: ListModel {
                ListElement { section: "recents"; uri: ""; name: ""; kind: "recent-strip"; icon: ""; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: ""; place: ""; provider: ""; host: ""; free: -1; total: -1; fs: ""; drive: ""; tiles: "[{\"id\":7,\"uri\":\"lautta://user-documents/a.md\",\"name\":\"a.md\",\"kind\":\"opened\",\"category\":\"text\",\"mimeType\":\"text/markdown\",\"thumbnailSource\":\"\"}]" }
                ListElement { section: "favourites"; uri: "lautta://user-documents/"; name: "Documents"; kind: "favourite"; icon: ""; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "1"; place: ""; provider: ""; host: ""; free: -1; total: -1; fs: ""; drive: ""; tiles: "" }
            }
        }
    }
}
