// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"

ApplicationWindow {
    id: win

    readonly property string base: "lautta://user-documents/sel_del/"
    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property var page
    property var owner
    property string gone
    property string why

    SearchTestSupport { id: support }

    Connections {
        target: Operations
        onRemoved: win.gone = urisJson
    }

    function finish(what) {
        App.setSetting("remorse_seconds", JSON.stringify(5))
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

    function ownerOf(where) {
        return findAll(where, function (x) { return x.runSelectionAction !== undefined }, [])[0]
    }

    Component.onCompleted: {
        support.prepare()
        App.setSetting("remorse_seconds", JSON.stringify(1))
        App.setSetting("view_mode", JSON.stringify("list"))
        support.write("Documents/sel_del/memo_one.txt", "1", 0)
        support.write("Documents/sel_del/memo_two.txt", "2", 0)
        support.write("Documents/sel_del/memo_three.txt", "3", 0)
        pageStack.push(searchPage, {}, PageStackAction.Immediate)
    }

    Component {
        id: searchPage

        SearchPage { rootUri: "lautta://user-documents/sel_del" }
    }

    Component {
        id: folderPage

        DirectoryPage { uri: "lautta://user-documents/sel_del" }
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
                if (win.named("searchList").count !== 3 || win.page.status !== PageStatus.Active)
                    break
                win.owner = win.ownerOf(win.page)
                win.named("selectResults").clicked(null)
                win.owner.results.toggle(win.base + "memo_one.txt")
                win.owner.runSelectionAction("delete")
                win.expect(!win.owner.selecting && win.owner.results.selectedCount === 0,
                           "the selection ends as the countdown starts")
                win.expect(win.gone === "" && win.named("searchList").count === 3, "the results stay until something is deleted")
                win.owner.startSelection()
                win.owner.results.toggle(win.base + "memo_two.txt")
                win.next()
                break
            case 2:
                win.why = "deleted " + win.gone + ", results " + win.named("searchList").count
                if (win.gone === "" || win.named("searchList").count !== 2)
                    break
                win.expect(win.gone === JSON.stringify([win.base + "memo_one.txt"]), "what was deleted: " + win.gone)
                win.expect(win.owner.selecting && win.owner.results.selectedCount === 1,
                           "what was picked during the countdown stays picked")
                pageStack.push(folderPage, {}, PageStackAction.Immediate)
                win.page = pageStack.currentPage
                win.gone = ""
                win.next()
                break
            case 3:
                win.owner = win.ownerOf(win.page)
                win.why = "files " + (win.owner ? win.owner.model.count : "no view")
                if (!win.owner || win.owner.model.count !== 2 || win.page.status !== PageStatus.Active)
                    break
                win.owner.startSelection()
                win.owner.model.select(win.base + "memo_two.txt")
                win.owner.runSelectionAction("delete")
                win.expect(!win.owner.selecting && win.owner.model.selectedCount === 0,
                           "the folder's selection ends as the countdown starts")
                win.owner.startSelection()
                win.owner.model.select(win.base + "memo_three.txt")
                win.next()
                break
            case 4:
                win.why = "deleted " + win.gone
                if (win.gone === "")
                    break
                win.expect(win.gone === JSON.stringify([win.base + "memo_two.txt"]), "deleted from the folder: " + win.gone)
                win.expect(win.owner.selecting && win.owner.model.selectedCount === 1,
                           "what was picked in the folder during the countdown stays picked")
                win.reachedEnd = true
                win.finish("")
                break
            }
        }
    }
}
