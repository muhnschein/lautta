// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"

ApplicationWindow {
    id: win

    readonly property string base: "lautta://user-documents/srch_share/"
    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property var page
    property string why

    SearchTestSupport { id: support }

    function finish(what) {
        if (what)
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

    function named(name) {
        var found = findAll(page, function (x) { return x.objectName === name }, [])
        return found.length > 0 ? found[0] : null
    }

    function results() {
        return findAll(page, function (x) { return x.heldAt !== undefined && x.model !== undefined }, [])[0].model
    }

    function buttons() {
        return named("searchSelectionPanel").buttons.map(function (b) { return b.id }).join(",")
    }

    Component.onCompleted: {
        support.prepare()
        App.setSetting("view_mode", JSON.stringify("list"))
        support.write("Documents/srch_share/memo_one.txt", "1", 0)
        support.write("Documents/srch_share/memo_box/inside.txt", "i", 0)
        pageStack.push(pageComponent, {}, PageStackAction.Immediate)
    }

    Component {
        id: pageComponent

        SearchPage { rootUri: "lautta://user-documents/srch_share" }
    }

    Timer {
        interval: 100
        repeat: true
        running: win.scenarioRunning
        onTriggered: {
            win.waited++
            if (win.waited > 150)
                return win.finish("step " + win.step + " timed out: " + win.why)
            switch (win.step) {
            case 0:
                win.page = pageStack.currentPage
                win.named("searchField").text = "memo"
                win.next()
                break
            case 1:
                win.why = "results " + win.named("searchList").count
                if (win.named("searchList").count !== 2 || win.page.status !== PageStatus.Active)
                    break
                win.named("selectResults").clicked(null)
                win.results().toggle(win.base + "memo_box")
                win.next()
                break
            case 2:
                win.why = "buttons " + win.buttons()
                if (win.buttons() === "done")
                    break
                win.expect(win.buttons() === "copy,cut,delete,more,done", "a found folder picked: no Share: " + win.buttons())
                win.results().toggle(win.base + "memo_one.txt")
                win.next()
                break
            case 3:
                win.why = "picked " + win.results().selectedCount
                if (win.results().selectedCount !== 2)
                    break
                win.expect(win.buttons().indexOf("share") < 0, "a file and a folder: no Share: " + win.buttons())
                win.results().toggle(win.base + "memo_box")
                win.next()
                break
            case 4:
                win.why = "buttons " + win.buttons()
                if (win.buttons().indexOf("share") !== 0)
                    break
                win.reachedEnd = true
                win.finish("")
                break
            }
        }
    }
}
