// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "wait.js" as Wait

ApplicationWindow {
    id: win

    readonly property string folder: "lautta://user-documents/"
    readonly property int amount: 60
    property bool reachedEnd

    initialPage: Component { Page { } }

    ViewerTools { id: tools }

    QtObject {
        id: answering

        property bool loading: true

        signal modelAboutToBeReset()
        signal countChanged()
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

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
        return cond
    }

    function until(cond, what) {
        return check(Wait.until(tools.pump, cond), "timed out waiting for " + what)
    }

    function name(i) {
        return "reveal-" + (i + 10) + ".md"
    }

    function onScreen(view, index) {
        var list = view.flickable
        var item = list.itemAt(list.width / 2, list.contentY + 1)
        return item !== null && list.indexAt(list.width / 2, list.contentY + 1) <= index
               && index <= list.indexAt(list.width / 2, list.contentY + list.height - 1)
    }

    function run() {
        for (var i = 0; i < amount; ++i)
            check(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), folder + name(i)), "fixture " + i)
        var target = folder + name(45)
        var page = pageStack.push(Qt.resolvedUrl("../../qml/pages/DirectoryPage.qml"),
                                  { "uri": folder, "revealUri": target }, PageStackAction.Immediate)
        if (!until(function () { return page.view && !page.view.model.loading && page.revealUri === "" }, "the file is pointed out"))
            return
        var model = page.view.model
        var index = model.indexOf(target)
        check(index > 0 && onScreen(page.view, index), "the file is on screen")
        var place = findAll(page, function (x) { return x.keepTop !== undefined && x.listModel !== undefined }, [])
        if (!check(place.length === 1, "one keeper of the list's place: " + place.length))
            return
        place[0].listModel = answering
        place[0].restart()
        answering.countChanged()
        check(!onScreen(page.view, index), "a folder still being read starts at its top")
        page.view.showIndex(index)
        check(onScreen(page.view, index), "pointed out while the folder is read")
        answering.countChanged()
        check(onScreen(page.view, index), "the fresh answer of a server leaves the file on screen")
        reachedEnd = true
    }

    Component.onCompleted: run()
}
