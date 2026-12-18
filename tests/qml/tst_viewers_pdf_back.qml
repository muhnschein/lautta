// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import QtQuick.Window 2.2 as QtQuick
import QtTest 1.0
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/viewers"
import "wait.js" as Wait

QtQuick.Window {
    id: window
    property bool reachedEnd

    property var __silica_applicationwindow_instance: app
    property var pageStack: app.pageStack

    ViewerTools { id: tools }
    TestEvent { id: events }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function waitFor(done, what) {
        Wait.until(tools.pump, done)
        return expect(done(), "timed out waiting for " + what)
    }

    function findAll(item, pred, out) {
        if (!item)
            return out
        if (pred(item) && out.indexOf(item) < 0)
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            findAll(kids[i], pred, out)
        return out
    }

    function named(root, name) {
        var all = findAll(root, function (x) { return x.objectName === name }, [])
        expect(all.length === 1, "one " + name + ": " + all.length)
        return all[0]
    }

    function settle(viewer) {
        var flicks = findAll(viewer, function (x) { return x.cancelFlick !== undefined && x.moving !== undefined }, [])
        for (var i = 0; i < flicks.length; ++i)
            flicks[i].cancelFlick()
        waitFor(function () {
            for (var j = 0; j < flicks.length; ++j) {
                if (flicks[j].moving)
                    return false
            }
            return true
        }, "the pages to stop")
    }

    function swipeRight(page) {
        var y = page.height * 0.7
        events.mousePress(page, 20, y, Qt.LeftButton, Qt.NoModifier, -1)
        for (var x = 30; x <= page.width - 20; x += 10)
            events.mouseMove(page, x, y, 15, Qt.LeftButton)
        events.mouseRelease(page, page.width - 20, y, Qt.LeftButton, Qt.NoModifier, 15)
    }

    function zoomedEdgeSwipeNeverLeavesPdf(viewer, below) {
        var view = named(viewer, "pdfPages")
        var pan = named(viewer, "pdfPan")
        if (!view || !pan)
            return
        expect(viewer.backNavigation, "fitted: back navigation")
        viewer.zoomTo(2.5, 0, view.height / 2)
        settle(viewer)
        if (!expect(Math.abs(pan.contentX) < 0.5 && pan.contentWidth > 2 * pan.width,
                    "zoomed at the page's left edge: " + pan.contentX + " " + pan.contentWidth))
            return
        expect(!viewer.backNavigation, "zoomed: no back navigation")

        swipeRight(viewer)
        tools.pump(1000)
        waitFor(function () { return !app.pageStack.busy }, "the page stack to rest")
        if (!expect(app.pageStack.currentPage === viewer && app.pageStack.depth === 2,
                    "zoomed, after a 1 s wait for nothing to happen, a swipe right at the page's left edge leaves the PDF open: depth "
                    + app.pageStack.depth)) {
            app.pageStack.pop(below, PageStackAction.Immediate)
            return
        }
        settle(viewer)
        expect(Math.abs(pan.contentX) < 0.5, "the page stays at its left edge: " + pan.contentX)

        viewer.zoomTo(1, 0, 0)
        waitFor(function () { return viewer.renderZoom === 1 }, "zoom back")
        expect(viewer.backNavigation, "zoomed out: back navigation again")
        swipeRight(viewer)
        waitFor(function () { return !app.pageStack.busy && app.pageStack.currentPage !== viewer }, "the swipe to end")
        expect(app.pageStack.currentPage === below, "zoomed out, a swipe right goes back: depth " + app.pageStack.depth)
    }

    Component.onCompleted: {
        if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/twelve-pages.pdf"), "lautta://user-documents/back.pdf"))
            console.error("FAILED: fixture not installed")
        var below = app.pageStack.push(emptyPage, {}, PageStackAction.Immediate)
        var viewer = app.pageStack.push(viewerComponent, {}, PageStackAction.Immediate)
        waitFor(function () { return viewer.document.loaded && !app.pageStack.busy }, "the PDF")
        named(viewer, "pdfPages").forceLayout()
        named(viewer, "pdfPages").positionViewAtIndex(4, ListView.Beginning)
        zoomedEdgeSwipeNeverLeavesPdf(viewer, below)
        if (app.pageStack.depth > 1)
            app.pageStack.pop(below, PageStackAction.Immediate)
        reachedEnd = true
    }

    width: 540
    height: 960

    ApplicationWindow {
        id: app
    }

    Component {
        id: emptyPage
        Page { }
    }

    Component {
        id: viewerComponent
        PdfViewer { uri: "lautta://user-documents/back.pdf" }
    }
}
