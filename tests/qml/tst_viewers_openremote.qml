// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/dialogs"
import "wait.js" as Wait

ApplicationWindow {
    id: window
    property bool reachedEnd
    property var fetchedUrls: []
    readonly property string localFile: "lautta://user-documents/clip.md"
    readonly property string secondFile: "lautta://user-documents/clip-2.md"

    ViewerTools { id: tools }

    function waitFor(done, what) {
        Wait.until(tools.pump, done)
        if (!done())
            console.error("FAILED: timed out waiting for " + what)
        return done()
    }

    function nothingIsPoppedWhileCovered(cover) {
        tools.pump(500)
        if (pageStack.currentPage === cover && pageStack.depth === 3)
            return true
        console.error("FAILED: nothing is popped while a page covers Getting page, depth " + pageStack.depth)
        return false
    }

    Component.onCompleted: {
        var page = pageStack.push(pageComponent, { "uri": "lautta://nv-nas/docs/notes.md" }, PageStackAction.Immediate)
        if (!waitFor(function () { return !page.working && page.errorKind !== "" }, "an unknown server's error"))
            return

        if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), localFile)
                || !tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), secondFile)) {
            console.error("FAILED: fixture")
            return
        }
        page = pageStack.push(pageComponent, { "uris": [localFile, secondFile], "share": true }, PageStackAction.Immediate)
        page.fetched.connect(function (fileUrls) { window.fetchedUrls = fileUrls })
        if (!waitFor(function () { return window.fetchedUrls.length > 0 }, "the shared files"))
            return
        var ends = function (url, tail) { return url.indexOf("file://") === 0 && url.slice(-tail.length) === tail }
        if (fetchedUrls.length !== 2 || !ends(fetchedUrls[0], "/Documents/clip.md")
                || !ends(fetchedUrls[1], "/Documents/clip-2.md")) {
            console.error("FAILED: every shared file is got, in order: " + JSON.stringify(fetchedUrls))
            return
        }
        if (!waitFor(function () { return pageStack.depth === 1 && !pageStack.busy }, "Getting page to close after share"))
            return

        window.fetchedUrls = []
        page = pageStack.push(pageComponent, { "uris": [localFile], "share": true })
        page.fetched.connect(function (fileUrls) { window.fetchedUrls = fileUrls })
        if (!waitFor(function () { return window.fetchedUrls.length === 1 }, "a file got while the page slides in"))
            return
        if (!waitFor(function () { return pageStack.depth === 1 && !pageStack.busy }, "Getting page to close after its slide-in"))
            return

        window.fetchedUrls = []
        page = pageStack.push(pageComponent, { "uris": [localFile], "share": true }, PageStackAction.Immediate)
        page.fetched.connect(function (fileUrls) { window.fetchedUrls = fileUrls })
        var cover = pageStack.push(coverComponent, {}, PageStackAction.Immediate)
        if (!waitFor(function () { return window.fetchedUrls.length === 1 }, "a file got under a page pushed on top"))
            return
        if (!nothingIsPoppedWhileCovered(cover))
            return
        pageStack.pop(page, PageStackAction.Immediate)
        if (!waitFor(function () { return pageStack.depth === 1 && !pageStack.busy }, "Getting page to close once back on top"))
            return
        reachedEnd = true
    }

    Component {
        id: pageComponent
        OpenRemoteDialog { }
    }

    Component {
        id: coverComponent
        Page { }
    }
}
