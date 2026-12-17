// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "wait.js" as Wait

ApplicationWindow {
    id: win
    property bool reachedEnd

    readonly property string base: "lautta://user-documents/FolderHeader/"
    readonly property int files: 72

    ViewerTools { id: tools }

    DirectoryModel { id: documents; uri: "lautta://user-documents/" }
    DirectoryModel { id: inside }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function waitFor(done, what) {
        Wait.until(tools.pump, done)
        return expect(done(), "timed out waiting for " + what)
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

    function named(root, name) {
        var all = findAll(root, function (x) { return x.objectName === name }, [])
        return expect(all.length === 1, "one item called " + name + ": " + all.length) ? all[0] : null
    }

    function viewOf(page) {
        var views = findAll(page, function (x) { return x.runAction !== undefined && x.startSelection !== undefined }, [])
        return expect(views.length === 1, "one folder view: " + views.length) ? views[0] : null
    }

    function isInside(ancestor, item) {
        for (var p = item; p; p = p.parent) {
            if (p === ancestor)
                return true
        }
        return false
    }

    function nameOf(i) {
        var n = i < 60 ? i : (i - 60) * 5
        var name = String.fromCharCode(97 + Math.floor(n / 10)) + n % 10
        return i < 60 ? name : name + " and a name long enough for two lines in the grid.md"
    }

    function rowHeights(f) {
        var out = []
        var kids = f.contentItem.children
        for (var i = 0; i < kids.length; ++i) {
            if (kids[i].regroup !== undefined && out.indexOf(kids[i].height) < 0)
                out.push(kids[i].height)
        }
        return out
    }

    function makeFolders() {
        documents.createFolder("FolderHeader")
        waitFor(function () { return documents.indexOf(base.replace(/\/$/, "")) >= 0 }, "the folder")
        inside.uri = base
        inside.createFolder("Child")
        inside.createFolder("Empty")
        inside.createFolder("Photos")
        waitFor(function () { return inside.count === 3 }, "its folders")
        for (var i = 0; i < files; ++i) {
            tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + nameOf(i))
            tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), base + "Child/" + nameOf(i))
        }
        for (var j = 0; j < 12; ++j)
            tools.installFixture(Qt.resolvedUrl("host/fixtures/photo.jpg"), base + "Photos/p" + j + ".jpg")
        inside.refresh()
        waitFor(function () { return inside.count === files + 3 }, "the files")
    }

    function push(uri, immediate) {
        pageStack.push(pageComponent, { "uri": uri }, immediate ? PageStackAction.Immediate : PageStackAction.Animated)
        return pageStack.currentPage
    }

    function listed(view, count) {
        return !view.model.loading && view.model.count === count
    }

    function settled() {
        return !pageStack.busy
    }

    function checkFixed(view, label) {
        var f = view.flickable
        var header = named(view, "folderHeader")
        if (!header)
            return
        f.forceLayout()
        expect(header.height > 0, label + ": the header has a height")
        expect(f.headerItem === null, label + ": the list or grid has no header of its own")
        expect(header.mapToItem(view, 0, 0).y === 0, label + ": the header is at the top of the page")
        expect(Math.abs(f.y - header.height) < 0.5, label + ": the content starts under the header: " + f.y + " vs " + header.height)
        expect(Math.abs(f.y + f.height - view.height) < 0.5, label + ": and runs to the bottom: " + (f.y + f.height) + " vs " + view.height)
        expect(f.clip, label + ": and is cut at the header")
        expect(f.contentY === f.originY, label + ": it starts at its top: " + f.contentY + " vs " + f.originY)
        expect(!isInside(f.contentItem, header), label + ": the header is not part of the content")
        f.contentY = f.originY + f.height * 2
        expect(f.contentY > f.originY + f.height, label + ": the content scrolls: " + f.contentY)
        expect(header.mapToItem(view, 0, 0).y === 0, label + ": the header stays when the content scrolls")
        f.contentY = f.originY
    }

    function checkFirstRow(view, label) {
        var f = view.flickable
        var header = named(view, "folderHeader")
        if (!view.gridMode || !header)
            return
        f.contentY = f.originY
        f.forceLayout()
        var cells = findAll(f.contentItem, function (x) { return x.captions !== undefined && x.counting !== undefined && x.parent }, [])
        var tops = []
        for (var i = 0; i < cells.length; ++i) {
            var top = Math.round(cells[i].mapToItem(view, 0, 0).y)
            if (tops.indexOf(top) < 0)
                tops.push(top)
        }
        tops.sort(function (a, b) { return a - b })
        if (!expect(tops.length > 1, label + ": two rows of tiles: " + tops))
            return
        expect(Math.abs(tops[0] - header.height - Theme.paddingMedium) < 1,
               label + ": the first row keeps a margin under the header: " + tops[0] + " vs " + header.height)
        var second = cells.filter(function (c) { return Math.round(c.mapToItem(view, 0, 0).y) === tops[1] })[0]
        expect(Math.abs(second.y) < 0.5 && Math.abs(second.height - second.parent.height) < 0.5,
               label + ": later rows start at their top: " + second.y + " " + second.height + " " + second.parent.height)
    }

    function checkSelectionHeight(view, label) {
        var f = view.flickable
        var header = named(view, "folderHeader")
        var bar = named(view, "folderPageHeader")
        if (!header || !bar)
            return
        var before = { "bar": bar.height, "header": header.height, "y": f.y }
        var same = function (when) {
            expect(bar.description === "", label + " " + when + ": no description: " + bar.description)
            expect(bar.height === before.bar && header.height === before.header,
                   label + " " + when + ": the header keeps its height: " + bar.height + " vs " + before.bar
                   + ", " + header.height + " vs " + before.header)
            expect(f.y === before.y && f.contentY === f.originY,
                   label + " " + when + ": the content stays put at its top: " + f.y + " vs " + before.y)
        }
        var title = named(view, "crumbTitle")
        view.startSelection()
        expect(title.text.indexOf("lautta-dir-selected") === 0, label + ": selecting shows the count: " + title.text)
        same("selecting")
        view.endSelection()
        expect(title.text === view.model.title, label + ": the name comes back: " + title.text)
        same("after selecting")
    }

    function checkPulley(view, label) {
        var f = view.flickable
        var host = named(view, "folderPulleyHost")
        var header = named(view, "folderHeader")
        var menus = findAll(view, function (x) { return x._isPullDownMenu === true }, [])
        if (!expect(menus.length === 1, label + ": one pulley: " + menus.length) || !host || !header)
            return
        var menu = menus[0]
        expect(menu.flickable === host && host.pullDownMenu === menu, label + ": the pulley is the host's")
        expect(!f.pullDownMenu && f.boundsBehavior === Flickable.StopAtBounds,
               label + ": the content has none and stops at its top: " + f.boundsBehavior)
        expect(isInside(host.contentItem, header) && isInside(host.contentItem, f),
               label + ": header and content are in the host")
        expect(host.contentHeight === host.height && host.contentY === 0 && host.height === view.height,
               label + ": the host fills the page and does not scroll: " + host.contentHeight + " " + host.height)
        var bottom = menu.mapToItem(view, 0, menu.height).y
        expect(Math.abs(bottom) < 1, label + ": the pulley comes out above the header: " + bottom)
        var by = Theme.itemSizeMedium
        var headerAt = header.mapToItem(view, 0, 0).y
        var contentAt = f.mapToItem(view, 0, 0).y
        host.contentY = -by
        expect(Math.abs(header.mapToItem(view, 0, 0).y - headerAt - by) < 0.5,
               label + ": pulled, the header moves: " + header.mapToItem(view, 0, 0).y)
        expect(Math.abs(f.mapToItem(view, 0, 0).y - contentAt - by) < 0.5,
               label + ": and the content with it: " + f.mapToItem(view, 0, 0).y)
        expect(f.contentY === f.originY, label + ": the content stays at its top: " + f.contentY)
        host.contentY = 0
    }

    function dragOn(item, x, from, to) {
        tools.mouse(item, "press", x, from)
        for (var i = 1; i <= 12; ++i)
            tools.mouse(item, "move", x, from + (to - from) * i / 12)
    }

    function letGo(item, x, at) {
        tools.mouse(item, "move", x, at)
        tools.mouse(item, "release", x, at)
    }

    function stop(flick) {
        flick.cancelFlick()
        flick.returnToBounds()
        waitFor(function () { return !flick.moving }, "the flickable to stop")
    }

    function checkGestures(view, label) {
        var f = view.flickable
        var host = named(view, "folderPulleyHost")
        var header = named(view, "folderHeader")
        if (!host || !header)
            return
        var page = pageStack.currentPage
        var x = f.width / 2
        f.contentY = f.originY
        dragOn(f, x, f.height * 0.8, f.height * 0.2)
        expect(f.contentY > f.originY + Theme.paddingSmall && host.contentY === 0,
               label + ": a drag up scrolls the content, not the host: " + f.contentY + " " + host.contentY)
        tools.mouse(f, "release", x, f.height * 0.2)
        stop(f)
        var scrolled = f.contentY
        dragOn(f, x, f.height * 0.2, f.height * 0.5)
        expect(f.contentY < scrolled - Theme.paddingSmall && f.contentY > f.originY && host.contentY === 0,
               label + ": a drag down on scrolled content scrolls it back, not the host: "
               + f.contentY + " vs " + scrolled + ", " + host.contentY)
        letGo(f, x, f.height * 0.2)
        stop(f)
        f.contentY = f.originY
        var headerAt = header.mapToItem(view, 0, 0).y
        dragOn(f, x, f.height * 0.2, f.height * 0.2 + Theme.itemSizeLarge)
        var pulled = -host.contentY
        expect(pulled > Theme.paddingLarge && f.contentY === f.originY,
               label + ": a drag down at the content's top pulls the host: " + host.contentY + ", content " + f.contentY)
        expect(Math.abs(header.mapToItem(view, 0, 0).y - headerAt - pulled) < 0.5,
               label + ": the header comes down with it: " + header.mapToItem(view, 0, 0).y + " vs " + pulled)
        expect(host.pullDownMenu && host.pullDownMenu.active, label + ": the pulley is out")
        letGo(f, x, f.height * 0.2)
        waitFor(function () { return !host.moving }, label + ": the host to settle")
        expect(pageStack.currentPage === page && !pageStack.busy, label + ": letting go where it started runs no entry")
        host.pullDownMenu.close(true)
        waitFor(function () { return !host.pullDownMenu.active && host.contentY === 0 }, label + ": the pulley to close")
    }

    function checkCrumbs(view, label) {
        var bar = named(view, "folderPageHeader")
        var crumbs = named(view, "folderCrumbs")
        var row = named(view, "crumbRow")
        var title = named(view, "crumbTitle")
        if (!bar || !crumbs || !row || !title)
            return
        expect(row.visible && crumbs.reserve > 0, label + ": the path shows beside the folder's name")
        expect(bar.title === "" && title.text === view.model.title, label + ": the line, not the stock title, names the folder: " + title.text)
        var start = Theme.itemSizeSmall
        expect(bar.leftMargin === start, label + ": the line keeps clear of where a tap goes a page back: " + bar.leftMargin)
        var left = row.mapToItem(bar, 0, 0).x
        expect(left >= start - 0.5, label + ": the path starts right of it: " + left)
        expect(Math.abs(title.mapToItem(bar, title.width, 0).x - (bar.width - Theme.horizontalPageMargin)) < 0.5,
               label + ": the name ends at the page margin: " + title.mapToItem(bar, title.width, 0).x)
        var top = title.mapToItem(bar, 0, 0).y
        expect(bar.titleHeight > 0 && top >= bar.topMargin && top + title.height <= bar.topMargin + bar.titleHeight,
               label + ": the line stands inside a stock title's line: " + top + " " + title.height + " vs " + bar.topMargin + " " + bar.titleHeight)
        expect(row.height === bar.height, label + ": a crumb is as tall as the header: " + row.height + " vs " + bar.height)
        expect(crumbs.menuMost === Math.floor((view.height - bar.height) / Theme.itemSizeSmall) && crumbs.menuMost > 0,
               label + ": folded folders fill at most the page below the header: " + crumbs.menuMost)
        view.startSelection()
        expect(!row.visible && crumbs.reserve === 0, label + ": selecting hides the path and gives the count the line")
        view.endSelection()
        expect(row.visible, label + ": the path comes back")
    }

    function checkLayout(page, label) {
        var view = viewOf(page)
        if (!view)
            return
        checkFixed(view, label)
        checkFirstRow(view, label)
        checkSelectionHeight(view, label)
        checkPulley(view, label)
        checkGestures(view, label)
        checkCrumbs(view, label)
    }

    function checkOrientations(mode) {
        App.setSetting("view_mode", JSON.stringify(mode))
        var page = push(base, true)
        waitFor(function () { return listed(viewOf(page), files + 3) }, "the folder")
        expect(viewOf(page).gridMode === (mode === "grid"), mode + " is shown")
        checkLayout(page, mode + " portrait")
        win.deviceOrientation = Orientation.Landscape
        waitFor(function () { return page.isLandscape && !page.orientationTransitionRunning }, "landscape")
        checkLayout(page, mode + " landscape")
        win.deviceOrientation = Orientation.Portrait
        waitFor(function () { return !page.isLandscape && !page.orientationTransitionRunning }, "portrait again")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function checkPlaceholder() {
        var page = push(base + "Empty/", true)
        var view = viewOf(page)
        var layer = named(view, "stateLayer")
        var note = named(view, "folderPlaceholder")
        waitFor(function () { return !view.model.loading && note && note.visible }, "the placeholder")
        if (layer && note) {
            var f = view.flickable
            var header = named(view, "folderHeader")
            var corner = layer.mapToItem(view, 0, 0)
            expect(Math.abs(corner.y - header.height) < 0.5 && Math.abs(layer.height - f.height) < 0.5,
                   "the states fill the area under the header: " + corner.y + " " + layer.height)
            var y = note.mapToItem(view, 0, 0).y
            expect(y >= header.height && y + note.height <= view.height,
                   "the placeholder is below the header: " + y + " " + note.height)
        }
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function openAtTop(from, uri, count, label) {
        from.openFolder(uri)
        var page = pageStack.currentPage
        var view = viewOf(page)
        var f = view.flickable
        Wait.until(tools.pump, function () {
            if (listed(view, count))
                return true
            expect(f.contentY === f.originY, label + ": at the top while it loads: " + f.contentY + " vs " + f.originY)
            return false
        })
        waitFor(settled, "the page to settle")
        expect(listed(view, count), label + ": listed")
        expect(f.contentY === f.originY && f.originY === 0, label + ": at the top once listed: " + f.contentY + " vs " + f.originY)
        return page
    }

    function checkNavigation(mode) {
        App.setSetting("view_mode", JSON.stringify(mode))
        var parentPage = push(base, true)
        var parentView = viewOf(parentPage)
        waitFor(function () { return listed(parentView, files + 3) }, "the folder")
        var f = parentView.flickable
        f.forceLayout()
        f.contentY = f.originY + f.height * 3
        f.forceLayout()
        var left = f.contentY
        var topItem = f.itemIndexAt(f.width / 2, left + 1)
        expect(left > f.originY + f.height && topItem > 0, mode + ": the parent is scrolled: " + left + " " + topItem)
        if (mode === "grid")
            expect(rowHeights(f).length > 1, "grid rows of different heights: " + rowHeights(f))
        var child = openAtTop(parentView, base + "Child/", files, mode + " child")
        pageStack.pop()
        waitFor(settled, "going back")
        waitFor(function () { return pageStack.currentPage === parentPage && !parentView.model.loading }, "the parent again")
        waitFor(function () { f.forceLayout(); return Math.abs(f.contentY - left) < 1 },
                mode + ": the old position: " + f.contentY + " vs " + left)
        var again = f.itemIndexAt(f.width / 2, f.contentY + 1)
        expect(again === topItem, mode + ": the same item at the top: " + again + " vs " + topItem)
        openAtTop(parentView, base + "Child/", files, mode + " child again")
        pageStack.pop(null, PageStackAction.Immediate)
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function checkPhotos() {
        App.setSetting("view_mode", JSON.stringify("list"))
        var parentPage = push(base, true)
        var parentView = viewOf(parentPage)
        waitFor(function () { return listed(parentView, files + 3) }, "the folder")
        var page = openAtTop(parentView, base + "Photos/", 12, "photos")
        var view = viewOf(page)
        var header = named(view, "folderHeader")
        var notices = findAll(view, function (x) {
            return x.actionText !== undefined && String(x.text).indexOf("lautta-dir-grid-suggested") === 0 && x.visible
        }, [])
        expect(view.gridMode && notices.length === 1, "the photos are a grid with its notice: " + view.gridMode + " " + notices.length)
        if (notices.length === 1 && header) {
            var bottom = notices[0].mapToItem(view, 0, notices[0].height).y
            expect(Math.abs(view.flickable.y - bottom) < 0.5 && Math.abs(header.height - bottom) < 0.5,
                   "the grid starts under the notice: " + view.flickable.y + " " + bottom + " " + header.height)
        }
        pageStack.pop(null, PageStackAction.Immediate)
        pageStack.pop(null, PageStackAction.Immediate)
    }

    Component.onCompleted: {
        makeFolders()
        checkOrientations("list")
        checkOrientations("grid")
        checkPlaceholder()
        checkNavigation("list")
        checkNavigation("grid")
        checkPhotos()
        App.setSetting("view_mode", JSON.stringify("list"))
        reachedEnd = true
    }

    Component {
        id: pageComponent

        DirectoryPage { }
    }
}
