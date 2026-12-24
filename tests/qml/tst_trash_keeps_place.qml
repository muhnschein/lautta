// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "wait.js" as Wait

ApplicationWindow {
    id: win

    readonly property int amount: 40
    property bool reachedEnd
    property bool removed

    initialPage: Component { Page { } }

    ViewerTools { id: tools }

    Connections {
        target: Operations
        onRemoved: win.removed = true
    }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
        return cond
    }

    function until(cond, what) {
        return check(Wait.until(tools.pump, cond), "timed out waiting for " + what)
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

    function texts(item) {
        return findAll(item, function (x) { return /^kept-\d\d\.md$/.test(x.text || "") }, [])
    }

    function top(list) {
        list.forceLayout()
        return list.itemAt(list.width / 2, list.contentY + list.height / 4)
    }

    function run() {
        var uris = []
        for (var i = 0; i < amount; ++i) {
            uris.push("lautta://user-documents/kept-" + (i + 10) + ".md")
            check(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), uris[i]), "fixture " + i)
        }
        Operations.remove(JSON.stringify(uris))
        until(function () { return win.removed }, "the files are in the Trash")
        var page = pageStack.push(Qt.resolvedUrl("../../qml/pages/TrashPage.qml"), {}, PageStackAction.Immediate)
        if (!until(function () { return page.listModel.count === amount }, "the Trash lists them"))
            return
        var list = findAll(page, function (x) { return x.forceLayout !== undefined && x.cacheBuffer !== undefined }, [])[0]
        list.positionViewAtIndex(25, ListView.Beginning)
        var row = top(list)
        var before = texts(row)[0].text
        var next = list.itemAt(list.width / 2, list.contentY + list.height / 4 + row.height)
        var menu = next._menuItem || next.openMenu()
        until(function () { return next.menuOpen && menu._expanded === true }, "the menu is open")
        var restore = findAll(menu, function (x) {
            return x.hasOwnProperty("__silica_menuitem") && (x.text === "Restore" || x.text === "lautta-trash-restore")
        }, [])
        if (!check(restore.length === 1, "one Restore in the menu"))
            return
        menu._activatedMenuItem(restore[0])
        until(function () { return page.listModel.count === amount - 1 && !list.moving }, "one file restored")
        until(function () { return texts(top(list)).length === 1 && texts(top(list))[0].text === before },
              before + " still at its place")
        reachedEnd = true
    }

    Component.onCompleted: run()
}
