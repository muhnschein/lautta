// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "../../qml/components/directory/ContextActions.js" as Actions

ApplicationWindow {
    id: win

    readonly property string base: "lautta://user-documents/srch_menu/"
    readonly property var menuIds: ["showFolder", "share", "copy", "cut", "rename", "delete", "more"]
    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property var page
    property var list
    property var menu
    property var tile
    property string held
    property string dragged
    property string why
    property bool dimSeen

    SearchTestSupport { id: support }
    ViewerTools { id: tools }

    function finish(what) {
        App.setSetting("view_mode", JSON.stringify("list"))
        App.setSetting("remorse_seconds", JSON.stringify(5))
        if (what)
            console.error("FAILED: " + what)
        scenarioRunning = false
    }

    function fail(what) {
        finish(what)
    }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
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

    function notices() {
        var out = []
        findAll(page, function (x) { return x.resources !== undefined }, []).forEach(function (item) {
            for (var i = 0; i < item.resources.length; ++i) {
                var r = item.resources[i]
                if (r.show !== undefined && r.text !== undefined && out.indexOf(r) < 0)
                    out.push(r)
            }
        })
        return out
    }

    function named(name) {
        var found = findAll(page, function (x) { return x.objectName === name }, [])
        return found.length > 0 ? found[0] : null
    }

    function rowCount() {
        list.forceLayout()
        return list.count
    }

    function widen() {
        list.cacheBuffer = 100000
        list.contentY += 1
        list.contentY -= 1
        list.forceLayout()
    }

    function rowOf(uri) {
        widen()
        var rows = findAll(list.contentItem, function (x) {
            return x.openMenu !== undefined && x.info !== undefined && x.info.uri === uri
        }, [])
        return rows.length > 0 ? rows[0] : null
    }

    function tileOf(name) {
        widen()
        var tiles = findAll(list.contentItem, function (x) { return x.objectName === "searchGridTile" && x.visible }, [])
        for (var i = 0; i < tiles.length; ++i) {
            if (findAll(tiles[i], function (x) { return x.metrics !== undefined && x.name === name }, []).length === 1)
                return tiles[i]
        }
        return null
    }

    function dragger() {
        return findAll(page, function (x) { return x.heldAt !== undefined && x.model !== undefined }, [])[0]
    }

    function results() {
        return dragger().model
    }

    function selectedNames() {
        return results().selectedUris().map(function (u) { return String(u).replace(/^.*\//, "") }).sort()
    }

    function hold(item) {
        list.contentY = Math.min(item.mapToItem(list.contentItem, 0, 0).y,
                                 list.originY + list.contentHeight - list.height)
        list.forceLayout()
        var strip = list.height
        var top = Math.max(0, item.mapToItem(list, 0, 0).y)
        var bottom = Math.min(strip, item.mapToItem(list, 0, item.height).y)
        if (bottom - top < 2)
            return false
        tools.mouse(item, "press", item.width / 2, list.mapToItem(item, 0, (top + bottom) / 2).y)
        return true
    }

    function moveOnto(item) {
        tools.mouse(item, "move", item.width / 2 - 4, item.height / 2 - 4)
        tools.mouse(item, "move", item.width / 2, item.height / 2)
    }

    function pulley() {
        return findAll(page, function (x) { return x._isPullDownMenu === true }, [])[0]
    }

    function menuTexts(menu) {
        return findAll(menu, function (x) { return x.hasOwnProperty("__silica_menuitem") && x.visible }, [])
               .map(function (x) { return x.text })
    }

    function expectMenu(menu, what) {
        var want = menuIds.map(function (id) { return Actions.text(id) })
        expect(JSON.stringify(menuTexts(menu)) === JSON.stringify(want),
               what + ": " + JSON.stringify(menuTexts(menu)) + " != " + JSON.stringify(want))
    }

    function activate(menu, id) {
        var items = findAll(menu, function (x) {
            return x.hasOwnProperty("__silica_menuitem") && x.visible && x.text === Actions.text(id)
        }, [])
        if (items.length !== 1)
            return false
        menu._activatedMenuItem(items[0])
        return true
    }

    function bare(uri) {
        return String(uri).replace(/\/+$/, "")
    }

    function buttons() {
        return named("searchSelectionPanel").buttons.map(function (b) { return b.id })
    }

    function inView(view, uri) {
        var f = view.flickable
        var row = view.model.indexOf(uri)
        var top = f.indexAt(f.width / 2, f.contentY + 1)
        var bottom = f.indexAt(f.width / 2, f.contentY + f.height - view.coveredHeight - 1)
        return row > 0 && top >= 0 && top <= row && (bottom < 0 || row <= bottom)
    }

    function flashing(uri) {
        return findAll(pageStack.currentPage, function (x) {
            return x.running === true && x.uri === uri && x.owner !== undefined
        }, []).length > 0
    }

    function shownOpacity(item) {
        var o = 1
        for (var x = item; x; x = x.parent)
            o *= x.opacity
        return o
    }

    function itemOpacities(uri) {
        var flashes = findAll(pageStack.currentPage, function (x) {
            return x.running !== undefined && x.uri !== undefined && x.owner !== undefined && x.color !== undefined
        }, [])
        var out = { "lit": [], "others": [] }
        flashes.forEach(function (f) {
            (f.uri === uri ? out.lit : out.others).push(shownOpacity(f.parent))
        })
        return out
    }

    function near(values, want) {
        return values.length > 0 && values.every(function (v) { return Math.abs(v - want) < 0.01 })
    }

    Component.onCompleted: {
        support.prepare()
        App.setSetting("view_mode", JSON.stringify("list"))
        App.setSetting("remorse_seconds", JSON.stringify(1))
        support.write("Documents/srch_menu/a/memo_one.txt", "1", 0)
        support.write("Documents/srch_menu/a/memo_two.txt", "2", 0)
        for (var i = 0; i < 30; ++i)
            support.write("Documents/srch_menu/a/filler_" + (i < 10 ? "0" : "") + i + ".txt", "f", 0)
        support.write("Documents/srch_menu/b/memo_three.txt", "3", 0)
        support.write("Documents/srch_menu/b/other_1.txt", "o", 0)
        support.write("Documents/srch_menu/b/other_2.txt", "o", 0)
        pageStack.push(pageComponent, {}, PageStackAction.Immediate)
    }

    Component {
        id: pageComponent

        SearchPage { rootUri: "lautta://user-documents/srch_menu" }
    }

    Timer {
        interval: 100
        repeat: true
        running: win.scenarioRunning
        onTriggered: {
            win.waited++
            if (win.waited > 150)
                return win.fail("step " + win.step + " timed out: " + win.why)
            switch (win.step) {
            case 0:
                win.page = pageStack.currentPage
                win.list = win.named("searchList")
                if (!win.list)
                    return win.fail("the result list is found")
                win.named("searchField").text = "memo"
                win.next()
                break
            case 1:
                if (win.rowCount() !== 3 || win.page.status !== PageStatus.Active)
                    break
                win.pulley().active = true
                win.expect(win.pulley().visible && win.named("selectResults").visible, "results bring Select to the pulley")
                win.pulley().active = false
                win.menu = win.rowOf(win.base + "a/memo_one.txt").openMenu()
                win.next()
                break
            case 2:
                if (!win.menu._expanded)
                    break
                win.expectMenu(win.menu, "a found file's menu")
                if (!win.activate(win.menu, "showFolder"))
                    return win.fail("the menu offers Show in folder")
                win.next()
                break
            case 3:
                var shown = pageStack.currentPage
                if (pageStack.busy || shown === win.page || shown.revealUri === undefined
                        || shown.status !== PageStatus.Active)
                    break
                win.expect(win.bare(shown.uri) === win.base + "a", "Show in folder opens the file's folder: " + shown.uri)
                win.expect(win.inView(shown.view, win.base + "a/memo_one.txt"),
                           "the found file is in view once the folder is shown")
                win.next()
                break
            case 4:
                var shownView = pageStack.currentPage.view
                win.why = "spotlight " + shownView.spotlight + " on " + shownView.spotlitUris
                if (!win.dimSeen) {
                    if (!win.flashing(win.base + "a/memo_one.txt") || shownView.spotlight < 1)
                        break
                    var dim = win.itemOpacities(win.base + "a/memo_one.txt")
                    win.expect(win.near(dim.lit, 1), "the shown file stays bright: " + JSON.stringify(dim.lit))
                    win.expect(win.near(dim.others, Theme.opacityLow),
                               "the other files dim while it flashes: " + JSON.stringify(dim.others))
                    win.dimSeen = true
                    break
                }
                if (shownView.spotlight > 0 || shownView.spotlitUris.length > 0)
                    break
                var after = win.itemOpacities(win.base + "a/memo_one.txt")
                win.expect(win.near(after.others, 1), "the other files brighten again: " + JSON.stringify(after.others))
                pageStack.pop()
                win.next()
                break
            case 5:
                if (pageStack.busy || pageStack.currentPage !== win.page || win.page.status !== PageStatus.Active)
                    break
                App.setSetting("view_mode", JSON.stringify("grid"))
                win.next()
                break
            case 6:
                var one = win.page.gridMode ? win.tileOf("memo_one.txt") : null
                var two = win.page.gridMode ? win.tileOf("memo_two.txt") : null
                win.why = "grid " + win.page.gridMode + ", tiles " + !!one + " " + !!two
                if (!one || !two)
                    break
                win.held = one.x < two.x ? "memo_one.txt" : "memo_two.txt"
                win.dragged = one.x < two.x ? "memo_two.txt" : "memo_one.txt"
                win.tile = win.tileOf(win.held)
                if (!win.hold(win.tile))
                    return win.fail("the held tile shows in the result list")
                win.next()
                break
            case 7:
                win.why = "selection bar " + win.named("searchSelectionPanel").open
                if (!win.named("searchSelectionPanel").open)
                    break
                win.expect(JSON.stringify(win.selectedNames()) === JSON.stringify([win.held]),
                           "holding a tile selects it: " + JSON.stringify(win.selectedNames()))
                win.expect(win.menuTexts(win.page).indexOf(Actions.text("showFolder")) < 0,
                           "holding a tile opens no item menu")
                win.expect(win.tile.lit, "the held tile shows as selected")
                win.moveOnto(win.tileOf(win.dragged))
                win.expect(JSON.stringify(win.selectedNames()) === JSON.stringify(["memo_one.txt", "memo_two.txt"]),
                           "dragging on selects the next tile: " + JSON.stringify(win.selectedNames()))
                tools.mouse(win.list, "release", 0, 0)
                win.named("searchSelectionPanel").run("done")
                win.expect(!win.named("searchSelectionPanel").open && win.results().selectedCount === 0,
                           "done ends the selection")
                App.setSetting("view_mode", JSON.stringify("list"))
                win.next()
                break
            case 8:
                if (win.page.gridMode || win.rowCount() !== 3)
                    break
                win.named("selectResults").clicked(null)
                win.next()
                break
            case 9:
                if (!win.named("searchSelectionPanel").open || win.named("searchSelectionPanel").moving)
                    break
                win.expect(win.named("searchPageHeader").title === qsTrId("lautta-dir-selected", 0),
                           "the header counts the selection: " + win.named("searchPageHeader").title)
                win.expect(win.rowOf(win.base + "a/memo_one.txt").menu === null, "no menu while selecting")
                var edge = win.list.mapToItem(null, 0, win.list.height - win.dragger().bottomInset).y
                var bar = win.named("searchSelectionPanel").mapToItem(null, 0, 0).y
                win.expect(Math.abs(edge - bar) < 1, "a drag scrolls from the selection bar's top edge: " + edge + " vs " + bar)
                win.named("searchSelectionPanel").run("done")
                win.next()
                break
            case 10:
                if (win.named("searchSelectionPanel").open || win.named("searchSelectionPanel").moving)
                    break
                if (!win.hold(win.rowOf(win.base + "a/memo_one.txt")))
                    return win.fail("the held row shows in the result list")
                win.named("selectResults").clicked(null)
                win.next()
                break
            case 11:
                win.why = "selected " + JSON.stringify(win.selectedNames())
                if (win.selectedNames().length === 0)
                    break
                win.expect(JSON.stringify(win.selectedNames()) === JSON.stringify(["memo_one.txt"]),
                           "holding a row while selecting selects it: " + JSON.stringify(win.selectedNames()))
                win.moveOnto(win.rowOf(win.base + "a/memo_two.txt"))
                tools.mouse(win.list, "release", 0, 0)
                win.expect(pageStack.currentPage === win.page, "a hold while selecting opens nothing")
                win.expect(JSON.stringify(win.selectedNames()) === JSON.stringify(["memo_one.txt", "memo_two.txt"]),
                           "dragging on selects the next row: " + JSON.stringify(win.selectedNames()))
                win.expect(JSON.stringify(win.buttons()) === JSON.stringify(["share", "copy", "cut", "delete", "more", "done"]),
                           "two files in one folder: " + JSON.stringify(win.buttons()))
                win.rowOf(win.base + "b/memo_three.txt").clicked(null)
                win.expect(pageStack.currentPage === win.page, "a tap while selecting opens nothing")
                win.expect(JSON.stringify(win.buttons()) === JSON.stringify(["share", "copy", "cut", "delete", "done"]),
                           "files of two folders: no More actions: " + JSON.stringify(win.buttons()))
                win.rowOf(win.base + "b/memo_three.txt").clicked(null)
                win.expect(win.named("searchPageHeader").title === qsTrId("lautta-dir-selected", 2),
                           "two selected: " + win.named("searchPageHeader").title)
                win.named("searchSelectionPanel").run("delete")
                win.next()
                break
            case 12:
                if (win.rowCount() !== 1 || support.exists("Documents/srch_menu/a/memo_one.txt")
                        || support.exists("Documents/srch_menu/a/memo_two.txt"))
                    break
                win.expect(!win.named("searchSelectionPanel").open, "deleting ends the selection")
                win.expect(win.rowOf(win.base + "b/memo_three.txt") !== null, "the unselected file stays")
                win.menu = win.rowOf(win.base + "b/memo_three.txt").openMenu()
                win.next()
                break
            case 13:
                if (!win.menu._expanded)
                    break
                if (!win.activate(win.menu, "rename"))
                    return win.fail("the menu offers Rename")
                win.next()
                break
            case 14:
                var dialog = pageStack.currentPage
                if (pageStack.busy || dialog.newName === undefined || dialog.status !== PageStatus.Active)
                    break
                var fields = win.findAll(dialog, function (x) {
                    return x.errorHighlight !== undefined && x.text === "memo_three.txt"
                }, [])
                if (fields.length !== 1)
                    return win.fail("the rename dialog shows the old name")
                fields[0].text = "note_three.txt"
                dialog.accept()
                win.next()
                break
            case 15:
                if (pageStack.busy || pageStack.currentPage !== win.page || !win.rowOf(win.base + "b/note_three.txt"))
                    break
                win.expect(support.exists("Documents/srch_menu/b/note_three.txt"), "the file is renamed on disk")
                win.expect(win.rowOf(win.base + "b/memo_three.txt") === null, "the old row is gone")
                win.named("selectResults").clicked(null)
                win.rowOf(win.base + "b/note_three.txt").clicked(null)
                win.expect(win.buttons().indexOf("more") >= 0, "one result picked: More actions: " + JSON.stringify(win.buttons()))
                win.named("searchSelectionPanel").run("more")
                win.next()
                break
            case 16:
                var more = pageStack.currentPage
                if (pageStack.busy || more.choose === undefined || more.status !== PageStatus.Active)
                    break
                var lastRow = more.actions[more.actions.length - 1]
                win.expect(lastRow.id === "copyPath" && lastRow.text === Actions.text("copyPath", { "pathKind": "local" }),
                           "More actions of one result end with Copy local path: " + JSON.stringify(lastRow))
                Clipboard.text = ""
                more.choose("copyPath")
                win.next()
                break
            case 17:
                if (pageStack.busy || pageStack.currentPage !== win.page)
                    break
                var copied = Clipboard.text
                win.expect(copied.charAt(0) === "/" && copied.slice(-"/Documents/srch_menu/b/note_three.txt".length)
                           === "/Documents/srch_menu/b/note_three.txt", "Copy local path puts the file's path on the clipboard: " + copied)
                win.expect(win.results().selectedCount === 0, "Copy local path ends the selection")
                win.expect(win.notices().filter(function (n) { return n.text === Actions.copiedText() }).length === 1,
                           "a notice says Copied")
                win.named("selectResults").clicked(null)
                win.rowOf(win.base + "b/note_three.txt").clicked(null)
                win.named("searchSelectionPanel").run("more")
                win.next()
                break
            case 18:
                var more = pageStack.currentPage
                if (pageStack.busy || more.choose === undefined || more.status !== PageStatus.Active)
                    break
                win.expect(more.actions.length > 0 && more.actions[0].id === "showFolder",
                           "More actions of one result start with Show in folder: "
                           + JSON.stringify(more.actions.map(function (a) { return a.id })))
                App.setSetting("view_mode", JSON.stringify("grid"))
                more.choose("showFolder")
                win.next()
                break
            case 19:
                var folder = pageStack.currentPage
                if (pageStack.busy || folder.revealUri === undefined || folder.status !== PageStatus.Active)
                    break
                win.expect(win.bare(folder.uri) === win.base + "b", "Show in folder from the selection opens the file's folder: " + folder.uri)
                win.expect(pageStack.previousPage(folder) === win.page, "back from the folder leads to the results")
                win.expect(win.results().selectedCount === 0, "Show in folder ends the selection")
                win.next()
                break
            case 20:
                var gridView = pageStack.currentPage.view
                win.why = "grid spotlight " + gridView.spotlight
                if (!win.flashing(win.base + "b/note_three.txt") || gridView.spotlight < 1)
                    break
                var tiles = win.itemOpacities(win.base + "b/note_three.txt")
                win.expect(gridView.gridMode, "the folder shows as a grid")
                win.expect(win.near(tiles.lit, 1), "the shown tile stays bright: " + JSON.stringify(tiles.lit))
                win.expect(win.near(tiles.others, Theme.opacityLow),
                           "the other tiles dim while it flashes: " + JSON.stringify(tiles.others))
                win.reachedEnd = true
                win.finish("")
                break
            }
        }
    }
}
