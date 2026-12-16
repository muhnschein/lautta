// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/viewers"

ApplicationWindow {
    id: window
    property bool reachedEnd
    readonly property string doc: "lautta://user-documents/links.md"
    readonly property string other: "lautta://user-documents/other.md"

    ViewerTools { id: tools }

    function waitFor(done, what) {
        for (var i = 0; i < 200 && !done(); ++i)
            tools.pump(50)
        if (!done())
            console.error("FAILED: timed out waiting for " + what)
        return done()
    }

    function named(item, name, out) {
        if (!item)
            return out
        if (item.objectName === name)
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            named(kids[i], name, out)
        if (item.contentItem)
            named(item.contentItem, name, out)
        return out
    }

    function settled() {
        return !pageStack.busy
    }

    Component.onCompleted: {
        if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/links.md"), doc)
                || !tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), other)) {
            console.error("FAILED: fixture")
            return
        }
        var page = pageStack.push(pageComponent, { "uri": doc }, PageStackAction.Immediate)
        var view = named(page, "readingView", [])[0]
        if (!waitFor(function () { return view.count > 60 }, "the document"))
            return
        var top = view.contentY
        page.follow("#details")
        var shown = view.indexAt(view.width / 2, view.contentY + view.height / 4)
        if (view.contentY <= top || shown < 60) {
            console.error("FAILED: an in-page link scrolls to its heading: " + top + " -> " + view.contentY + ", row " + shown)
            return
        }
        page.follow("/etc/passwd")
        page.follow("ftp://example.org/")
        if (pageStack.depth !== 1) {
            console.error("FAILED: links that go nowhere open nothing")
            return
        }
        page.follow("other.md")
        if (!waitFor(function () { return settled() && pageStack.depth === 2 }, "the nearby file to open"))
            return
        if (pageStack.currentPage.uri !== other) {
            console.error("FAILED: the nearby file opens in Lautta: " + pageStack.currentPage.uri)
            return
        }
        pageStack.pop(page, PageStackAction.Immediate)
        page.follow("backup.rar")
        if (!waitFor(function () { return settled() && pageStack.depth === 2 }, "the folder of a file Lautta can't show"))
            return
        if (pageStack.currentPage.uri !== App.parentUri("lautta://user-documents/backup.rar")) {
            console.error("FAILED: a file Lautta can't show opens its folder, not another app: " + pageStack.currentPage.uri)
            return
        }
        pageStack.pop(page, PageStackAction.Immediate)
        page.follow("https://example.org/phish?id=1")
        if (!waitFor(function () { return settled() && pageStack.depth === 2 }, "the web link's question"))
            return
        if (pageStack.currentPage.url !== "https://example.org/phish?id=1") {
            console.error("FAILED: a web link asks first, showing its address: " + pageStack.currentPage.url)
            return
        }
        pageStack.pop(page, PageStackAction.Immediate)
        reachedEnd = true
    }

    Component {
        id: pageComponent
        MarkdownViewer { }
    }
}
