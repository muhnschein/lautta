// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/viewers"
import "wait.js" as Wait

ApplicationWindow {
    id: window
    property bool reachedEnd
    readonly property string file: "lautta://user-documents/zoom-place.pdf"
    readonly property string strip: "lautta://user-documents/zoom-strip.pdf"

    ViewerTools { id: tools }
    PdfDocument { id: probe }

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

    function pagesOf(viewer) {
        var found = findAll(viewer, function (x) { return x.objectName === "pdfPages" }, [])
        expect(found.length === 1, "one list of pages: " + found.length)
        return found[0]
    }

    function open(uri) {
        var viewer = pageStack.push(viewerComponent, { "uri": uri }, PageStackAction.Immediate)
        waitFor(function () { return viewer.document.loaded && !pageStack.busy }, "the PDF")
        pagesOf(viewer).forceLayout()
        return viewer
    }

    function placeAt(view, y) {
        var sheet = view.itemAt(view.width / 2, view.contentY + y)
        return sheet ? sheet.pageIndex + (view.contentY + y - sheet.y) / sheet.height : -1
    }

    function goTo(view, index, part) {
        view.positionViewAtIndex(index, ListView.Beginning)
        view.contentY += part * view.itemAt(view.width / 2, view.contentY + 1).height
        view.forceLayout()
    }

    function redrawn(viewer, view) {
        waitFor(function () { return viewer.renderZoom === viewer.zoom && !view.moving && !view.movingVertically }, "the sharp page")
    }

    function stacked(viewer, view, index) {
        waitFor(function () {
            var sheet = viewer.sheetOf(index)
            var above = viewer.sheetOf(index - 1)
            return sheet && above && Math.abs(above.y + above.height + view.spacing - sheet.y) < 0.5
        }, "page " + (index + 1) + " right below the one before")
    }

    function samePlace(view, y, before, what) {
        var now = placeAt(view, y)
        expect(before >= 0 && Math.abs(now - before) < 0.02, what + ": " + before + " before, " + now + " after")
    }

    function zoomKeepsWhatIsUnderTheFinger(viewer, view) {
        var pages = [0, 4, 8, 10]
        var fingers = [0.1, 0.5, 0.9]
        for (var p = 0; p < pages.length; ++p) {
            for (var f = 0; f < fingers.length; ++f) {
                goTo(view, pages[p], 0.4)
                var y = view.height * fingers[f]
                var before = placeAt(view, y)
                if (before < 0) {
                    y += 2 * view.spacing
                    before = placeAt(view, y)
                }
                var label = "page " + (pages[p] + 1) + ", finger at " + fingers[f]
                viewer.zoomTo(2.5, view.width / 2, y)
                samePlace(view, y, before, label + ", double tap")
                redrawn(viewer, view)
                samePlace(view, y, before, label + ", double tap, a moment later")
                viewer.zoomTo(1, view.width / 2, y)
                samePlace(view, y, before, label + ", double tap back")
                redrawn(viewer, view)
                samePlace(view, y, before, label + ", double tap back, a moment later")
                for (var i = 1; i <= 15; ++i)
                    viewer.zoomTo(1 + i * 0.1, view.width / 2, y)
                view.returnToBounds()
                redrawn(viewer, view)
                samePlace(view, y, before, label + ", pinch")
                viewer.zoomTo(1, view.width / 2, y)
                redrawn(viewer, view)
            }
        }
    }

    function zoomEndsWithAPageOnScreen(viewer, view) {
        view.positionViewAtEnd()
        viewer.zoomTo(4, view.width / 2, view.height - 1)
        expect(placeAt(view, 1) >= 0 && placeAt(view, view.height - 2) >= 0, "zoomed in at the end, pages fill the screen")
        viewer.zoomTo(1, view.width / 2, 1)
        expect(Math.floor(placeAt(view, view.height - 2)) === 11, "zoomed out at the end, the last page ends the screen: " + placeAt(view, view.height - 2))
        expect(placeAt(view, 1) >= 0 && placeAt(view, view.height - 2) >= 0, "zoomed out at the end, pages fill the screen")
        goTo(view, 0, 0)
        viewer.zoomTo(4, view.width / 2, 1)
        viewer.zoomTo(1, view.width / 2, view.height - 1)
        expect(Math.floor(placeAt(view, 1)) === 0, "zoomed out at the start, the first page starts the screen: " + placeAt(view, 1))
    }

    function aShortPageStaysAtTheTop() {
        var viewer = open(strip)
        var view = pagesOf(viewer)
        if (!expect(viewer.document.heightFor(0, view.width) < view.height / 2, "a page shorter than the screen"))
            return
        for (var zoom = 1; zoom < 4; zoom += 0.5) {
            viewer.zoomTo(zoom, view.width / 2, view.height / 4)
            viewer.zoomTo(1, view.width / 2, view.height * 0.8)
            expect(Math.abs(view.contentY - viewer.sheetOf(0).y) < 1, "back from " + zoom + ", the page starts the screen: "
                   + view.contentY + " vs " + viewer.sheetOf(0).y)
        }
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function turningKeepsTheLine(viewer, view, index) {
        goTo(view, index - 2, 0.3)
        view.contentY += 2 * viewer.step(index)
        waitFor(function () { return viewer.sheetOf(index + 1) !== undefined }, "the pages below")
        expect(viewer.sheetOf(index - 2) !== undefined, "the pages above are still there")
        var before = placeAt(view, 1)
        var upright = viewer.width
        window.deviceOrientation = Orientation.Landscape
        waitFor(function () { return viewer.width !== upright && !viewer.orientationTransitionRunning }, "landscape")
        stacked(viewer, view, index)
        samePlace(view, 1, before, "page " + (index + 1) + " turned to landscape")
        viewer.zoomTo(2, view.width / 2, 1)
        redrawn(viewer, view)
        samePlace(view, 1, before, "page " + (index + 1) + " zoomed in landscape")
        window.deviceOrientation = Orientation.Portrait
        waitFor(function () { return viewer.width === upright && !viewer.orientationTransitionRunning }, "portrait")
        expect(viewer.zoom === 1, "turning fits the page again: " + viewer.zoom)
        stacked(viewer, view, index)
        samePlace(view, 1, before, "page " + (index + 1) + " turned back")
    }

    function zoomedReadingPlaceIsKept(viewer, view) {
        goTo(view, 4, 0.2)
        viewer.zoomTo(2, view.width / 2, 1)
        viewer.zoomTo(1, view.width / 2, 1)
        expect(viewer.topPage === 4, "page 5 at the top: " + (viewer.topPage + 1))
        expect(viewer.currentPage === Math.floor(placeAt(view, view.height / 2)) + 1, "page named: " + viewer.currentPage)
        probe.uri = file
        waitFor(function () {
            probe.reload()
            Wait.until(tools.pump, function () { return !probe.loading })
            return probe.lastPage === 4
        }, "page 5 kept: " + probe.lastPage)
    }

    Component.onCompleted: {
        if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/twelve-pages.pdf"), file)
                || !tools.installFixture(Qt.resolvedUrl("host/fixtures/one-strip.pdf"), strip))
            console.error("FAILED: fixture not installed")
        pageStack.push(emptyPage, {}, PageStackAction.Immediate)
        var viewer = open(file)
        var view = pagesOf(viewer)
        zoomKeepsWhatIsUnderTheFinger(viewer, view)
        zoomEndsWithAPageOnScreen(viewer, view)
        turningKeepsTheLine(viewer, view, 6)
        turningKeepsTheLine(viewer, view, 10)
        zoomedReadingPlaceIsKept(viewer, view)
        pageStack.pop(null, PageStackAction.Immediate)
        aShortPageStaysAtTheTop()
        reachedEnd = true
    }

    Component {
        id: emptyPage
        Page { allowedOrientations: Orientation.All }
    }

    Component {
        id: viewerComponent
        PdfViewer { }
    }
}
