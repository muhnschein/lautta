// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components/directory"
import "edges.js" as Edges
import "wait.js" as Wait

ApplicationWindow {
    id: win
    property bool reachedEnd

    readonly property string base: "lautta://user-documents/GridRows/"
    readonly property string longName: "abcdefghijklmnopqrstuvwxyz-abcdefghijklmnopqrstuvwxyz.txt"
    readonly property var names: ["A", "B", "C", longName, "e", "f", "g", "h", "i"]
    property var view: pageStack.currentPage ? pageStack.currentPage.view : null

    ViewerTools { id: tools }
    GridMetrics { id: metrics }
    DirectoryModel { id: documents; uri: "lautta://user-documents/" }
    DirectoryModel { id: folder }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function same(a, b, what) {
        return expect(JSON.stringify(a) === JSON.stringify(b), what + ": " + JSON.stringify(a) + " != " + JSON.stringify(b))
    }

    function waitFor(done, what) {
        Wait.until(tools.pump, done)
        return expect(done(), "timed out waiting for " + what)
    }

    function find(item, pred) {
        if (!item)
            return null
        if (pred(item))
            return item
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i) {
            var found = find(kids[i], pred)
            if (found)
                return found
        }
        return null
    }

    function named(item, name) {
        return find(item, function (x) { return x.objectName === name })
    }

    function makeFolder() {
        documents.createFolder("GridRows")
        waitFor(function () { return documents.indexOf(base.replace(/\/$/, "")) >= 0 }, "the folder")
        folder.uri = base
        for (var i = 0; i < 3; ++i)
            folder.createFolder(names[i])
        waitFor(function () { return folder.count === 3 }, "its folders")
        for (var j = 3; j < names.length; ++j)
            tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + names[j])
        folder.refresh()
        waitFor(function () { return folder.count === names.length }, "its files")
    }

    function rowsOf(flick) {
        flick.forceLayout()
        var out = []
        var kids = flick.contentItem.children
        for (var i = 0; i < kids.length; ++i) {
            if (kids[i].regroup !== undefined)
                out.push(kids[i])
        }
        return out.sort(function (a, b) { return a.first - b.first })
    }

    function cellsOf(row) {
        var out = []
        for (var i = 0; i < row.children.length; ++i) {
            if (row.children[i].captions !== undefined)
                out.push(row.children[i])
        }
        return out.sort(function (a, b) { return a.x - b.x })
    }

    function namesIn(rows) {
        return rows.map(function (row) {
            return cellsOf(row).map(function (c) { return c.itemName !== undefined ? c.itemName : c.name })
        })
    }

    function regrouped(grid) {
        var rows = rowsOf(grid)
        return rows.every(function (row) {
            var cells = cellsOf(row)
            return cells.length === Math.max(0, Math.min(grid.columns, view.model.count - row.first))
                && cells.every(function (c, i) { return view.model.indexOf(win.base + c.itemName) === row.first + i })
        })
    }

    function cellHeight(width, nameLines, captionLines) {
        return metrics.cellHeight(width, nameLines * metrics.nameLineHeight + captionLines * metrics.captionHeight)
    }

    function checkTight(cell, name) {
        var label = named(cell, "gridName")
        var lines = metrics.nameLines(name, cell.width - 2 * cell.gap - 2 * metrics.nameMargin)
        expect(Math.abs(label.height - lines.length * metrics.nameLineHeight) < 0.5
               && label.contentHeight <= label.height + 0.5,
               name + ": the name is as high as its " + lines.length + " lines: " + label.height)
        var bottom = label.mapToItem(cell, 0, label.height).y
        for (var i = 0; i < cell.captions.length; ++i) {
            var line = named(cell, "gridCaption" + i)
            var top = line ? line.mapToItem(cell, 0, 0).y : -1
            expect(Math.abs(top - bottom) < 0.5, name + ": caption line " + i + " right under the line before: "
                   + top + " vs " + bottom)
            if (line)
                bottom = top + line.height
        }
        expect(named(cell, "gridCaption" + cell.captions.length) === null, name + ": no empty line under its captions")
        expect(Math.abs(cell.implicitHeight - (bottom + cell.gap + Theme.paddingSmall / 2)) < 0.5,
               name + ": the cell ends a gap and half a padding under its last line: " + cell.implicitHeight + " vs " + bottom)
    }

    function leadOf(row) {
        return row.first === 0 ? Theme.paddingMedium : 0
    }

    function checkRows(rows, label) {
        for (var r = 0; r < rows.length; ++r) {
            var cells = cellsOf(rows[r])
            var lead = leadOf(rows[r])
            var tallest = 0
            for (var i = 0; i < cells.length; ++i) {
                tallest = Math.max(tallest, cells[i].implicitHeight)
                expect(Math.abs(cells[i].y - lead) < 0.5 && Math.abs(cells[i].height - (rows[r].height - lead)) < 0.5,
                       label + ": a cell fills its row " + r + " under the row's lead: " + cells[i].y + " " + cells[i].height)
                checkTight(cells[i], cells[i].itemName !== undefined ? cells[i].itemName : cells[i].name)
            }
            expect(rows[r].height === lead + tallest, label + ": row " + r + " is its lead plus its tallest cell: "
                   + rows[r].height + " vs " + lead + " + " + tallest)
        }
    }

    function checkEdges(rows, label) {
        var cells = rows.reduce(function (all, row) { return all.concat(cellsOf(row)) }, [])
        same(Edges.problem(cells.map(iconOf), cells.map(function (c) { return named(c, "gridName") }), view, Theme.paddingSmall),
             "", label + ": thumbnails reach the screen's edges")
    }

    function iconOf(cell) {
        return find(cell, function (x) { return x.thumbnailReady !== undefined })
    }

    function counted(rows) {
        return cellsOf(rows[0]).every(function (c) { return c.captions.length === 1 })
    }

    function checkPortrait(grid) {
        var tile = grid.cellWidth - 2 * metrics.gap - 2 * metrics.nameMargin
        expect(metrics.nameLines("A", tile).length === 1 && metrics.nameLines("e", tile).length === 1
               && metrics.nameLines(longName, tile).length === 2, "short names take one line, the long one two")
        var rows = rowsOf(grid)
        same(namesIn(rows), [names.slice(0, 3), names.slice(3, 6), names.slice(6, 9)], "3 per row in reading order")
        if (rows.length !== 3)
            return
        var folders = cellsOf(rows[0])
        expect(folders.every(function (c) { return c.counting && find(c, function (x) { return x.minLines === 1 }) }),
               "a folder's count has its line while it comes")
        waitFor(function () { return counted(rows) }, "the counts")
        same([rows[0].height, rows[1].height, rows[2].height],
             [Theme.paddingMedium + cellHeight(grid.cellWidth, 1, 1), cellHeight(grid.cellWidth, 2, 2), cellHeight(grid.cellWidth, 1, 2)],
             "each row only as tall as what its tallest tile shows")
        expect(rows[0].height < rows[1].height, "a row of one-line names with a count is shorter than one with a two-line name")
        checkRows(rows, "portrait")
        checkEdges(rows, "portrait")
    }

    function checkWidths(view) {
        var grid = view.flickable
        var narrow = view.width
        view.width = 5 * grid.tileWidth
        waitFor(function () { return grid.columns === 5 && rowsOf(grid).length === 2 }, "a wider view with 5 per row")
        var rows = rowsOf(grid)
        same(namesIn(rows), [names.slice(0, 5), names.slice(5, 9)], "the items regrouped")
        checkRows(rows, "wide")
        checkEdges(rows, "wide")
        view.width = narrow
        waitFor(function () { return grid.columns === 3 && rowsOf(grid).length === 3 }, "3 per row again")
        same(namesIn(rowsOf(grid)), [names.slice(0, 3), names.slice(3, 6), names.slice(6, 9)], "and the rows of 3 again")
    }

    function cellNamed(grid, name) {
        var rows = rowsOf(grid)
        for (var r = 0; r < rows.length; ++r) {
            var cells = cellsOf(rows[r])
            for (var i = 0; i < cells.length; ++i) {
                if (cells[i].itemName === name)
                    return cells[i]
            }
        }
        expect(false, "no cell called " + name)
        return null
    }

    function moveTo(grid, index) {
        var c = cellNamed(grid, names[index])
        if (!c)
            return
        tools.mouse(c, "move", c.width / 2 - 4, c.height / 2 - 4)
        tools.mouse(c, "move", c.width / 2, c.height / 2)
    }

    function selected() {
        return view.model.selectedUris().map(function (u) { return view.model.indexOf(u) })
    }

    function range(first, last) {
        var out = []
        for (var i = first; i <= last; ++i)
            out.push(i)
        return out
    }

    function checkDrag(grid) {
        var held = cellNamed(grid, "B")
        if (!held)
            return
        tools.mouse(held, "press", held.width / 2, held.height / 2)
        waitFor(function () { return String(selected()) === "1" }, "holding to select")
        moveTo(grid, 4)
        same(selected(), range(1, 4), "past the end of the row into the taller one")
        moveTo(grid, 7)
        same(selected(), range(1, 7), "on into the next row")
        moveTo(grid, 5)
        same(selected(), range(1, 5), "back up the rows")
        moveTo(grid, 0)
        same(selected(), [0, 1], "and back to the start")
        tools.mouse(grid, "release", 0, 0)
        same(selected(), [0, 1], "letting go keeps the range")
        var p = grid.contentItem.mapFromItem(cellNamed(grid, "e"), 0, 0)
        same(grid.itemIndexAt(p.x + 1, p.y + 1), 4, "the item at a point of a taller row")
        same([grid.itemIndexAt(0, p.y + 1), grid.itemIndexAt(grid.width - 1, p.y + 1)], [3, 5],
             "a finger at the screen's edge is on the tile there")
        var icon = iconOf(held)
        icon.isSymlink = true
        expect(icon.selected && Edges.overhang(icon) === 0,
               "the frame and the link mark stay on the tile, so none is cut off at the screen's edge: " + Edges.overhang(icon))
        view.endSelection()
    }

    function checkInsert(view) {
        var grid = view.flickable
        var tall = view.height
        view.height = 300
        grid.forceLayout()
        grid.contentY = grid.originY + 120
        grid.forceLayout()
        var top = grid.contentY
        tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + "d")
        var jumps = Edges.jumps(rowsOf(grid).reduce(function (all, row) { return all.concat(cellsOf(row)) }, []))
        view.model.refresh()
        waitFor(function () { return view.model.count === names.length + 1 && rowsOf(grid).length === 4 && regrouped(grid) },
                "the new item's row")
        var rows = rowsOf(grid)
        same(namesIn(rows), [names.slice(0, 3), [longName, "d", "e"], ["f", "g", "h"], ["i"]], "the rows after it regrouped")
        checkRows(rows, "with the new item")
        same(jumps, [], "no tile changes size on its way to its new place")
        var last = cellNamed(grid, "i")
        var p = grid.contentItem.mapFromItem(last, last.width / 2, last.height - 1)
        same([grid.itemIndexAt(p.x, p.y), grid.itemIndexAt(p.x + grid.cellWidth, p.y)], [names.length, -1],
             "the last item, and nothing past it")
        expect(Math.abs(grid.contentY - top) < 0.5, "the view keeps its position: " + grid.contentY + " vs " + top)
        view.height = tall
    }

    function findRows(item) {
        var out = []
        var walk = function (x) {
            if (x.tiles !== undefined && x.first !== undefined)
                out.push(x)
            var kids = x.children || []
            for (var i = 0; i < kids.length; ++i)
                walk(kids[i])
        }
        walk(item)
        return out
    }

    Component.onCompleted: {
        App.setSetting("view_mode", JSON.stringify("grid"))
        App.setSetting("show_hidden", JSON.stringify(false))
        makeFolder()
        pageStack.push(pageComponent, {}, PageStackAction.Immediate)
        waitFor(function () { return view && !view.model.loading && view.model.count === names.length }, "the grid")
        if (expect(view.gridMode && view.flickable.columns === 3, "a grid of 3 per row")) {
            checkPortrait(view.flickable)
            checkWidths(view)
            checkDrag(view.flickable)
            checkInsert(view)
        }
        App.setSetting("view_mode", JSON.stringify("list"))
        reachedEnd = true
    }

    Component {
        id: pageComponent

        Page {
            property alias view: grid

            DirectoryView {
                id: grid

                width: parent.width
                height: 1200
                uri: win.base
            }
        }
    }
}
