// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/viewers"
import "wait.js" as Wait

ApplicationWindow {
    id: window
    property bool reachedEnd

    ViewerTools { id: tools }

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
        return findAll(root, function (x) { return x.objectName === name }, [])
    }

    function thumbs(root) {
        return named(root, "pdfPageThumb").filter(function (x) {
            return String(x.source).indexOf("image://lautta-pdf-thumb/") === 0
        })
    }

    function tileOf(grid, index) {
        var tiles = named(grid, "pdfPageTile").filter(function (x) { return x.current !== undefined && x.visible })
        for (var i = 0; i < tiles.length; ++i) {
            var n = named(tiles[i], "pdfPageNumber")[0]
            if (n && n.text === String(index + 1))
                return tiles[i]
        }
        return null
    }

    function isInside(ancestor, item) {
        for (var p = item; p; p = p.parent) {
            if (p === ancestor)
                return true
        }
        return false
    }

    function onScreen(grid, item) {
        var top = item.mapToItem(grid, 0, 0).y
        return top >= 0 && top + item.height <= grid.height
    }

    function menuItems(viewer) {
        var menus = findAll(viewer, function (x) { return x._isPullDownMenu === true }, [])
        if (!expect(menus.length === 1, "one pulley: " + menus.length))
            return {}
        var menu = menus[0]
        var flick = menu.flickable
        flick.contentY = flick.originY
        var x = flick.width / 2
        var from = flick.height * 0.2
        tools.mouse(flick, "press", x, from)
        for (var i = 1; i <= 12; ++i)
            tools.mouse(flick, "move", x, from + Theme.itemSizeLarge * i / 12)
        waitFor(function () { return menu.active }, "the pulley to come out")
        var names = ["lautta-viewers-pdf-search", "lautta-viewers-pdf-contents", "lautta-viewers-pdf-pages-menu",
                     "lautta-viewers-pdf-contents-and-pages"].map(function (id) { return qsTrId(id) })
        var items = findAll(menu, function (x) { return names.indexOf(x.text) >= 0 && x.visible }, [])
        var shown = {}
        for (var k = 0; k < items.length; ++k)
            shown[items[k].text] = Array.prototype.indexOf.call(items[k].parent.children, items[k])
        tools.mouse(flick, "move", x, from)
        tools.mouse(flick, "release", x, from)
        menu.close(true)
        waitFor(function () { return !menu.active && !flick.moving }, "the pulley to close")
        return shown
    }

    function checkMenu(viewer, outlined) {
        var shown = menuItems(viewer)
        var contents = shown[qsTrId("lautta-viewers-pdf-contents")]
        var pages = shown[qsTrId("lautta-viewers-pdf-pages-menu")]
        var search = shown[qsTrId("lautta-viewers-pdf-search")]
        expect(pages !== undefined && search !== undefined && pages > search,
               "the pulley has Pages, after Search: " + JSON.stringify(shown))
        expect(shown[qsTrId("lautta-viewers-pdf-contents-and-pages")] === undefined,
               "no Contents and pages entry: " + JSON.stringify(shown))
        if (outlined)
            expect(contents !== undefined && contents > search && contents < pages,
                   "with an outline, Contents sits between Search and Pages: " + JSON.stringify(shown))
        else
            expect(contents === undefined, "without an outline, no Contents: " + JSON.stringify(shown))
    }

    function checkGoTo(viewer) {
        viewer.showPages()
        waitFor(function () { return pageStack.currentPage !== viewer && !pageStack.busy }, "Pages for Go to page")
        var fields = findAll(pageStack.currentPage, function (x) { return x.target !== undefined && x.placeholderText !== undefined }, [])
        if (!expect(fields.length === 1 && fields[0].visible, "Pages shows the Go to page field: " + fields.length))
            return
        fields[0].text = "45"
        expect(fields[0].target === 44 && !fields[0].errorHighlight, "45 is page index 44: " + fields[0].target)
        fields[0].text = "61"
        expect(fields[0].target < 0 && fields[0].errorHighlight, "61 is past the end: " + fields[0].target)
        pageStack.pop(viewer, PageStackAction.Immediate)
        waitFor(function () { return pageStack.currentPage === viewer && !pageStack.busy }, "back from Pages")
    }

    function checkEdges(grid, label) {
        var last = grid.columns - 1
        var ends = [29 - last, 29].map(function (index) { return named(tileOf(grid, index), "pdfPageSheet")[0] })
        if (!expect(29 % grid.columns === last && ends[0] && ends[1], label + ": page 30's row is on screen"))
            return
        var right = grid.width - last * grid.cellWidth - ends[1].x - ends[1].width
        expect(Math.abs(ends[0].x - Theme.horizontalPageMargin) < 0.5
               && right > Theme.horizontalPageMargin - 0.5 && right <= Theme.horizontalPageMargin + grid.columns,
               label + ": a row keeps the page's side margin: " + ends[0].x + " left, " + right + " right")
    }

    function checkPages(viewer, label) {
        var view = named(viewer, "pdfPages")[0]
        view.positionViewAtIndex(29, ListView.Beginning)
        waitFor(function () { return viewer.currentPage === 30 }, label + ": page 30 in the viewer")
        viewer.showPages()
        waitFor(function () { return pageStack.currentPage !== viewer && !pageStack.busy }, label + ": the Pages page")
        var pages = pageStack.currentPage
        var grid = named(pages, "pdfPagesGrid")[0]
        if (!expect(grid && pages.pageCount === 60 && pages.currentPage === 29,
                    label + ": Pages knows 60 pages and page 30: " + pages.pageCount + " " + pages.currentPage))
            return
        expect(grid.count === 60, label + ": a tile per page: " + grid.count)
        var asked = thumbs(grid)
        expect(asked.length > 0 && asked.length < 60,
               label + ": only tiles near the screen ask for a thumbnail: " + asked.length + " of 60")
        var current = tileOf(grid, 29)
        if (!expect(current && onScreen(grid, current), label + ": page 30's tile is on screen"))
            return
        checkEdges(grid, label)
        var frames = findAll(grid, function (x) { return x.border !== undefined && x.visible && x.border.color === Theme.highlightColor }, [])
        expect(frames.length === 1 && current.current && isInside(current, frames[0]),
               label + ": page 30 and only it is marked: " + frames.length)
        var image = named(current, "pdfPageThumb")[0]
        waitFor(function () { return image.status === Image.Ready }, label + ": page 30's thumbnail")
        expect(image.width <= grid.sheetWidth + 0.5 && image.height <= Math.ceil(grid.sheetWidth * 1.5) + 0.5
               && image.width > 0 && image.sourceSize.width === grid.sheetWidth,
               label + ": the thumbnail fits its tile: " + image.width + "x" + image.height + " in " + grid.sheetWidth)
        expect(image.implicitWidth <= grid.sheetWidth, label + ": drawn at tile width, not page width: " + image.implicitWidth)

        grid.positionViewAtEnd()
        var last = null
        waitFor(function () { last = tileOf(grid, 59); return last !== null }, label + ": the last tile")
        tools.mouse(last, "press", last.width / 2, last.height / 2)
        tools.mouse(last, "release", last.width / 2, last.height / 2)
        waitFor(function () { return pageStack.currentPage === viewer && !pageStack.busy }, label + ": back in the viewer")
        expect(viewer.topPage === 59 || viewer.currentPage === 60,
               label + ": a tap went to page 60: top " + viewer.topPage + ", current " + viewer.currentPage)
    }

    function checkMixed(viewer) {
        viewer.showPages()
        waitFor(function () { return pageStack.currentPage !== viewer && !pageStack.busy }, "Pages of the mixed PDF")
        var grid = named(pageStack.currentPage, "pdfPagesGrid")[0]
        var tall = tileOf(grid, 0)
        var wide = tileOf(grid, 1)
        if (!expect(tall && wide, "both tiles of the mixed PDF"))
            return
        var shown = [tall, wide].map(function (tile) {
            var image = named(tile, "pdfPageThumb")[0]
            waitFor(function () { return image.status === Image.Ready }, "thumbnail of page " + named(tile, "pdfPageNumber")[0].text)
            var number = named(tile, "pdfPageNumber")[0]
            var top = image.mapToItem(tile, 0, 0).y
            return { top: top, bottom: top + image.height, width: image.width, height: image.height,
                     number: number.mapToItem(tile, 0, 0).y }
        })
        var t = shown[0]
        var w = shown[1]
        expect(Math.abs(w.width - grid.sheetWidth) <= 1 && w.height < grid.sheetHeight / 2,
               "the landscape page fills the tile's width: " + w.width + "x" + w.height + " in " + grid.sheetWidth + "x" + grid.sheetHeight)
        expect(Math.abs(t.height - grid.sheetHeight) <= 2,
               "the tall page, twice as high as wide, fills the tile's height to a pixel of its width: " + t.height + " in " + grid.sheetHeight)
        expect(Math.abs(w.bottom - t.bottom) <= 0.5 && w.top > t.top + grid.sheetHeight / 2,
               "the landscape page sits on the same line as the tall one: " + JSON.stringify(shown))
        expect(Math.abs(w.number - w.bottom) <= 0.5 && Math.abs(t.number - t.bottom) <= 0.5 && w.number === t.number,
               "each number sits right under its page, on one line: " + JSON.stringify(shown))
        pageStack.pop(viewer, PageStackAction.Immediate)
        waitFor(function () { return pageStack.currentPage === viewer && !pageStack.busy }, "back from the mixed Pages")
    }

    function checkLandscape(viewer) {
        viewer.showPages()
        waitFor(function () { return pageStack.currentPage !== viewer && !pageStack.busy }, "Pages of the landscape PDF")
        var grid = named(pageStack.currentPage, "pdfPagesGrid")[0]
        expect(Math.abs(grid.sheetHeight - grid.sheetWidth * 595 / 842) <= 1,
               "a landscape document has landscape tiles: " + grid.sheetWidth + "x" + grid.sheetHeight)
        for (var i = 0; i < 3; ++i) {
            var tile = tileOf(grid, i)
            if (!expect(tile, "tile of landscape page " + (i + 1)))
                continue
            var image = named(tile, "pdfPageThumb")[0]
            waitFor(function () { return image.status === Image.Ready }, "thumbnail of landscape page " + (i + 1))
            var top = image.mapToItem(tile, 0, 0).y
            var number = named(tile, "pdfPageNumber")[0].mapToItem(tile, 0, 0).y
            expect(Math.abs(image.width - grid.sheetWidth) <= 1 && Math.abs(image.height - grid.sheetHeight) <= 1
                   && top <= Theme.paddingMedium + 1 && Math.abs(number - top - image.height) <= 1,
                   "landscape page " + (i + 1) + " fills its tile, no gap above it: " + image.width + "x" + image.height
                   + " at " + top + ", number at " + number + ", sheet " + grid.sheetWidth + "x" + grid.sheetHeight)
        }
        pageStack.pop(viewer, PageStackAction.Immediate)
        waitFor(function () { return pageStack.currentPage === viewer && !pageStack.busy }, "back from the landscape Pages")
    }

    Component.onCompleted: {
        if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/sixty-pages.pdf"), "lautta://user-documents/pages-sixty.pdf")
                || !tools.installFixture(Qt.resolvedUrl("host/fixtures/linked.pdf"), "lautta://user-documents/pages-linked.pdf")
                || !tools.installFixture(Qt.resolvedUrl("host/fixtures/two-pages.pdf"), "lautta://user-documents/pages-mixed.pdf")
                || !tools.installFixture(Qt.resolvedUrl("host/fixtures/landscape-pages.pdf"), "lautta://user-documents/pages-landscape.pdf"))
            console.error("FAILED: fixture not installed")
        pageStack.push(emptyPage, {}, PageStackAction.Immediate)
        var viewer = pageStack.push(viewerComponent, {}, PageStackAction.Immediate)
        waitFor(function () { return viewer.document.loaded && !pageStack.busy }, "the PDF")
        checkMenu(viewer, false)
        checkGoTo(viewer)
        checkPages(viewer, "portrait")
        window.deviceOrientation = Orientation.Landscape
        waitFor(function () { return viewer.isLandscape && !viewer.orientationTransitionRunning }, "landscape")
        checkPages(viewer, "landscape")
        window.deviceOrientation = Orientation.Portrait
        waitFor(function () { return !viewer.isLandscape && !viewer.orientationTransitionRunning }, "portrait again")
        var linked = pageStack.push(linkedComponent, {}, PageStackAction.Immediate)
        waitFor(function () { return linked.document.loaded && !pageStack.busy }, "the linked PDF")
        checkMenu(linked, true)
        var mixed = pageStack.push(mixedComponent, {}, PageStackAction.Immediate)
        waitFor(function () { return mixed.document.loaded && !pageStack.busy }, "the mixed PDF")
        checkMixed(mixed)
        var landscape = pageStack.push(landscapeComponent, {}, PageStackAction.Immediate)
        waitFor(function () { return landscape.document.loaded && !pageStack.busy }, "the landscape PDF")
        checkLandscape(landscape)
        reachedEnd = true
    }

    Component {
        id: emptyPage
        Page { }
    }

    Component {
        id: linkedComponent
        PdfViewer { uri: "lautta://user-documents/pages-linked.pdf" }
    }

    Component {
        id: mixedComponent
        PdfViewer { uri: "lautta://user-documents/pages-mixed.pdf" }
    }

    Component {
        id: landscapeComponent
        PdfViewer { uri: "lautta://user-documents/pages-landscape.pdf" }
    }

    Component {
        id: viewerComponent
        PdfViewer { uri: "lautta://user-documents/pages-sixty.pdf" }
    }
}
