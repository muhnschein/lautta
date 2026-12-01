// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0

ApplicationWindow {
    id: win

    readonly property string folder: "lautta://user-documents/"
    readonly property var files: ["trash-grid-a.md", "trash-grid-b.md"]
    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property bool removed
    property var page
    property var gone: []
    property var row
    property var menu

    ViewerTools { id: tools }

    Connections {
        target: Operations
        onRemoved: win.removed = true
        onFailed: win.fail("the delete failed: " + kind)
    }

    initialPage: Component {
        Page { }
    }

    function fail(what) {
        App.setSetting("view_mode", JSON.stringify("list"))
        App.setSetting("remorse_seconds", JSON.stringify(5))
        console.error("FAILED: " + what)
        scenarioRunning = false
    }

    function next() {
        step++
        waited = 0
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

    function tile(name) {
        var views = findAll(win.page, function(x) { return x.forceLayout !== undefined && x.cacheBuffer !== undefined }, [])
        for (var v = 0; v < views.length; ++v)
            views[v].forceLayout()
        var tiles = findAll(win.page, function(x) { return x.objectName === "trashGridTile" && x.visible }, [])
        for (var i = 0; i < tiles.length; ++i) {
            if (findAll(tiles[i], function(x) { return x.captions !== undefined && x.name === name }, []).length === 1)
                return tiles[i]
        }
        return null
    }

    function rowOf(tile) {
        var row = tile
        while (row && row.objectName !== "trashGridRow")
            row = row.parent
        return row
    }

    function holdTile(name) {
        var t = tile(name)
        win.row = rowOf(t)
        if (!win.row)
            return win.fail("the grid row of " + name)
        t.openMenu()
        win.menu = win.row._menuItem || win.row.openMenu()
        return true
    }

    function menuShown() {
        return win.menu && win.row.menuOpen && win.menu._expanded === true
    }

    function deleteNow(menu) {
        var items = findAll(menu, function(x) {
            return x.hasOwnProperty("__silica_menuitem")
                   && (x.text === "Delete now" || x.text === "lautta-trash-delete-now")
        }, [])
        if (items.length !== 1)
            return win.fail("one Delete now in the tile's menu: " + items.length)
        menu._activatedMenuItem(items[0])
        return true
    }

    function remorse() {
        var found = findAll(win.contentItem, function(x) {
            return x._countdown !== undefined && x.execute !== undefined && x.active === true
        }, [])
        return found.length === 1 ? found[0] : null
    }

    Timer {
        interval: 100
        repeat: true
        running: win.scenarioRunning
        onTriggered: {
            win.waited++
            if (win.waited > 100)
                return win.fail("step " + win.step + " timed out, page " + (win.page ? win.page.status + " grid " + win.page.gridMode : "none")
                                + ", tiles " + win.findAll(win.page, function(x) { return x.objectName === "trashGridTile" }, []).length
                                + ", remorse " + !!win.remorse() + ", removed " + JSON.stringify(win.gone)
                                + ", row " + !!win.row + " menu open " + (win.row ? win.row.menuOpen : "-")
                                + ", menu " + (win.menu ? win.menu._expanded : "none"))
            switch (win.step) {
            case 0:
                for (var i = 0; i < win.files.length; ++i) {
                    if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), win.folder + win.files[i]))
                        return win.fail("fixture " + win.files[i])
                }
                Operations.remove(JSON.stringify(win.files.map(function(f) { return win.folder + f })))
                win.next()
                break
            case 1:
                if (!win.removed)
                    break
                App.setSetting("view_mode", JSON.stringify("grid"))
                App.setSetting("remorse_seconds", JSON.stringify(60))
                win.page = pageStack.push(Qt.resolvedUrl("../../qml/pages/TrashPage.qml"))
                win.page.listModel.removedItem.connect(function(id) { win.gone.push(id) })
                win.next()
                break
            case 2:
                if (win.page.status !== PageStatus.Active || !win.page.gridMode || !win.tile(win.files[0]) || !win.tile(win.files[1]))
                    break
                if (win.holdTile(win.files[0]) !== true)
                    return
                win.next()
                break
            case 3:
                if (!win.menuShown())
                    break
                if (win.deleteNow(win.menu) !== true)
                    return
                win.next()
                break
            case 4:
                if (!win.remorse() || win.row.menuOpen)
                    break
                if (win.holdTile(win.files[1]) !== true)
                    return
                win.next()
                break
            case 5:
                if (!win.menuShown())
                    break
                if (win.deleteNow(win.menu) !== true)
                    return
                win.next()
                break
            case 6:
                if (win.gone.length === 0 || win.tile(win.files[0]))
                    break
                if (win.gone.length !== 1)
                    return win.fail("one item deleted for good when the second delete starts: " + win.gone.length)
                var pending = win.remorse()
                if (!pending)
                    return win.fail("the second delete waits out its own countdown")
                pending.cancel()
                win.next()
                break
            case 7:
                if (win.remorse())
                    break
                if (!win.tile(win.files[1]) || win.gone.length !== 1)
                    return win.fail("the cancelled delete keeps its item in the Trash")
                App.setSetting("view_mode", JSON.stringify("list"))
                App.setSetting("remorse_seconds", JSON.stringify(5))
                win.reachedEnd = true
                win.scenarioRunning = false
                break
            }
        }
    }
}
