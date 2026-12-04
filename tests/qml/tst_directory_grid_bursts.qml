// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components/directory"

ApplicationWindow {
    id: win

    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property int burst: 0
    property var present: []
    property var view: pageStack.currentPage ? pageStack.currentPage.view : null
    readonly property int files: 400
    readonly property int bursts: 10

    SearchTestSupport { id: support }

    function fail(what) {
        console.error("FAILED: " + what)
        scenarioRunning = false
    }

    function next() {
        step++
        waited = 0
    }

    function numbered(n) {
        return "zq" + ("00" + n).slice(-3) + ".bin"
    }

    function plain(text) {
        return text.replace(/<[^>]*>/g, "").replace(/\n/g, "")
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

    function rowsOf(flick) {
        flick.forceLayout()
        var out = []
        var kids = flick.contentItem.children
        for (var i = 0; i < kids.length; ++i) {
            if (kids[i].regroup !== undefined && kids[i].visible)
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

    function readLabels(rows) {
        for (var r = 0; r < rows.length; ++r) {
            var cells = cellsOf(rows[r])
            for (var i = 0; i < cells.length; ++i) {
                var label = find(cells[i], function (x) { return x.objectName === "gridName" })
                if (label)
                    plain(label.text)
            }
        }
    }

    function tilesInOrder() {
        var grid = view.flickable
        var rows = rowsOf(grid)
        readLabels(rows)
        if (rows.length < 2)
            return "only " + rows.length + " rows"
        for (var r = 0; r < rows.length; ++r) {
            var cells = cellsOf(rows[r])
            var wanted = Math.min(grid.columns, view.model.count - rows[r].first)
            if (cells.length !== wanted)
                return "row from " + rows[r].first + " has " + cells.length + " tiles, not " + wanted
            for (var i = 0; i < cells.length; ++i) {
                if (cells[i].itemName !== numbered(present[rows[r].first + i]))
                    return "tile " + (rows[r].first + i) + " shows " + cells[i].itemName
            }
        }
        return ""
    }

    function writeBurst(b) {
        var per = files / 2 / bursts
        var now = present.slice()
        for (var j = 0; j < per; ++j) {
            var n = 2 * (b + bursts * j) + 1
            support.write("Documents/grid_bursts/" + numbered(n), "z", 1000000000)
            now.push(n)
        }
        present = now.sort(function (x, y) { return x - y })
        view.model.refresh()
    }

    Component.onCompleted: {
        support.prepare()
        App.setSetting("view_mode", JSON.stringify("grid"))
        App.setSetting("show_hidden", JSON.stringify(false))
        var evens = []
        for (var n = 0; n < files; n += 2) {
            support.write("Documents/grid_bursts/" + numbered(n), "z", 1000000000)
            evens.push(n)
        }
        present = evens
        pageStack.push(pageComponent, {}, PageStackAction.Immediate)
    }

    Component {
        id: pageComponent

        Page {
            property alias view: folder

            DirectoryView {
                id: folder

                width: parent.width
                height: parent.height
                uri: "lautta://user-documents/grid_bursts/"
            }
        }
    }

    Timer {
        interval: 100
        repeat: true
        running: win.scenarioRunning
        onTriggered: {
            win.waited++
            if (win.waited > 300)
                return win.fail("step " + win.step + " timed out: " + (win.view ? win.tilesInOrder() : "no view"))
            switch (win.step) {
            case 0:
                if (!win.view || win.view.model.loading || win.view.model.count !== win.files / 2)
                    break
                if (!win.view.gridMode)
                    return win.fail("the folder shows tiles")
                if (win.tilesInOrder() !== "")
                    break
                win.next()
                break
            case 1:
                win.tilesInOrder()
                win.writeBurst(win.burst)
                win.burst++
                if (win.burst === win.bursts)
                    win.next()
                break
            case 2:
                if (win.view.model.count !== win.files || win.tilesInOrder() !== "")
                    break
                App.setSetting("view_mode", JSON.stringify("list"))
                win.reachedEnd = true
                win.scenarioRunning = false
                break
            }
        }
    }
}
