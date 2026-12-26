// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "edges.js" as Edges

ApplicationWindow {
    id: win

    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property var page
    property var field
    property var list
    property var jumps
    readonly property int files: 600

    SearchTestSupport { id: support }

    function fail(what) {
        console.error("FAILED: " + what)
        scenarioRunning = false
    }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
    }

    function next() {
        step++
        waited = 0
    }

    function findAll(item, pred, out) {
        if (!item)
            return out
        if (pred(item))
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            findAll(kids[i], pred, out)
        return out
    }

    function named(name) {
        return findAll(page, function (x) { return x.objectName === name }, [])[0]
    }

    function numbered(n) {
        return "zq" + ("00" + n).slice(-3) + ".bin"
    }

    function plain(text) {
        return text.replace(/<[^>]*>/g, "").replace(/\n/g, "")
    }

    function tilesInOrder() {
        var rows = findAll(list.contentItem, function (x) { return x.objectName === "searchGridRow" }, [])
        var seen = 0
        for (var r = 0; r < rows.length; ++r) {
            var tiles = findAll(rows[r], function (x) { return x.objectName === "searchGridTile" }, [])
            for (var i = 0; i < tiles.length; ++i) {
                var tile = tiles[i]
                var index = rows[r].first + Math.round(tile.x / page.cellWidth)
                var name = findAll(tile, function (x) { return x.nameLines !== undefined }, [])[0].name
                if (name !== numbered(index))
                    return "tile " + index + " shows " + name
                var label = findAll(tile, function (x) { return x.objectName === "gridName" }, [])[0]
                if (plain(label.text).indexOf("zq") !== 0)
                    return "tile " + index + " is labelled " + plain(label.text)
                seen++
            }
        }
        return seen < page.columns ? "only " + seen + " tiles" : ""
    }

    function checkEdges() {
        var tiles = findAll(list.contentItem, function (x) { return x.thumbnailReady !== undefined }, [])
        var names = findAll(list.contentItem, function (x) { return x.objectName === "gridName" }, [])
        var problem = Edges.problemAtWidths(tiles, names, page, Theme.paddingSmall)
        expect(problem === "", "thumbnails reach the screen's edges: " + problem)
        tiles[0].selected = true
        expect(Edges.overhang(tiles[0]) === 0, "a selected tile's frame stays on the tile: " + Edges.overhang(tiles[0]))
        var row = findAll(list.contentItem, function (x) { return x.objectName === "searchGridRow" && x.first === page.columns }, [])[0]
        expect(row && list.itemIndexAt(0, row.y + 1) === page.columns
               && list.itemIndexAt(page.cellWidth - Theme.paddingSmall + 1, row.y + 1) === page.columns + 1
               && list.itemIndexAt(list.width - 1, row.y + 1) === 2 * page.columns - 1,
               "a finger at the screen's edge, or on a tile's left side, is on that tile")
    }

    Component.onCompleted: {
        support.prepare()
        App.setSetting("view_mode", JSON.stringify("grid"))
        for (var n = 0; n < files; ++n)
            support.write("Documents/srch_grid/" + (n % 2 ? "odd" : "even") + "/" + numbered(n), "z", 1000000000)
        pageStack.push(pageComponent, {}, PageStackAction.Immediate)
    }

    Component {
        id: pageComponent
        SearchPage { rootUri: "lautta://user-documents/srch_grid" }
    }

    Timer {
        interval: 100
        repeat: true
        running: win.scenarioRunning
        onTriggered: {
            win.waited++
            if (win.waited > 300)
                return win.fail("step " + win.step + " timed out" + (win.list ? ": " + win.list.count + " rows, " + win.tilesInOrder() : ""))
            switch (win.step) {
            case 0:
                win.page = pageStack.currentPage
                win.field = win.named("searchField")
                win.list = win.named("searchList")
                if (!win.field || !win.list)
                    return win.fail("field and list are found")
                win.expect(win.page.gridMode, "the page shows tiles")
                win.field.forceActiveFocus()
                win.field.text = "zq"
                win.next()
                break
            case 1:
                win.list.forceLayout()
                if (win.list.count !== Math.ceil(win.files / win.page.columns))
                    break
                if (win.tilesInOrder() !== "")
                    break
                win.next()
                break
            case 2:
                win.list.forceLayout()
                win.expect(win.list.count === Math.ceil(win.files / win.page.columns),
                           "every result has its place in a row of tiles: " + win.list.count)
                win.expect(win.tilesInOrder() === "", "tiles stand in rank order, each in its place: " + win.tilesInOrder())
                win.checkEdges()
                win.jumps = Edges.jumps(win.findAll(win.list.contentItem, function (x) { return x.objectName === "searchGridTile" }, []))
                win.field.text = "'zq00"
                win.next()
                break
            case 3:
                win.list.forceLayout()
                if (win.list.count !== Math.ceil(10 / win.page.columns) || win.tilesInOrder() !== "")
                    break
                win.expect(win.jumps.length === 0, "no tile changes size on its way to its new place: " + win.jumps)
                win.reachedEnd = true
                win.scenarioRunning = false
                break
            }
        }
    }
}
