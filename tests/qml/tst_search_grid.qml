// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: win

    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property var page
    property var field
    property var list
    readonly property int files: 600

    SearchTestSupport { id: support }

    function fail(what) {
        console.error("FAILED: " + what)
        scenarioRunning = false
    }

    function next() {
        step++
        waited = 0
    }

    function named(name) {
        return Find.named(page, name)[0]
    }

    function numbered(n) {
        return "zq" + ("00" + n).slice(-3) + ".bin"
    }

    function plain(text) {
        return text.replace(/<[^>]*>/g, "").replace(/\n/g, "")
    }

    function tilesInOrder() {
        var rows = Find.named(list.contentItem, "searchGridRow")
        var seen = 0
        for (var r = 0; r < rows.length; ++r) {
            var tiles = Find.named(rows[r], "searchGridTile")
            for (var i = 0; i < tiles.length; ++i) {
                var tile = tiles[i]
                var index = rows[r].first + Math.round(tile.x / page.cellWidth)
                var name = Find.all(tile, function (x) { return x.nameLines !== undefined })[0].name
                if (name !== numbered(index))
                    return "tile " + index + " shows " + name
                var label = Find.named(tile, "gridName")[0]
                if (plain(label.text).indexOf("zq") !== 0)
                    return "tile " + index + " is labelled " + plain(label.text)
                seen++
            }
        }
        return seen < page.columns ? "only " + seen + " tiles" : ""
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
                Check.that(win.page.gridMode, "the page shows tiles")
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
                Check.that(win.list.count === Math.ceil(win.files / win.page.columns),
                           "every result has its place in a row of tiles: " + win.list.count)
                Check.that(win.tilesInOrder() === "", "tiles stand in rank order, each in its place: " + win.tilesInOrder())
                win.field.text = "'zq00"
                win.next()
                break
            case 3:
                win.list.forceLayout()
                if (win.list.count !== Math.ceil(10 / win.page.columns) || win.tilesInOrder() !== "")
                    break
                win.reachedEnd = true
                win.scenarioRunning = false
                break
            }
        }
    }
}
