// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "../../qml/components/directory"
import "../../qml/components/directory/PathFold.js" as PathFold
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: win
    property bool reachedEnd

    readonly property string docs: "lautta://user-documents/"
    readonly property string longName: "Delta" + new Array(11).join("AndOnAndOn")
    readonly property var names: ["Crumbs", "Alpha", "Beta", "Gamma", longName]
    readonly property string homeRow: "lautta-home-title"

    ViewerTools { id: tools }

    DirectoryModel { id: maker }

    PathModel { id: deep }

    FontMetrics {
        id: stockTitle

        font.pixelSize: Theme.fontSizeLarge
    }

    FontMetrics {
        id: lineText

        font.pixelSize: Theme.fontSizeMedium
        font.family: Theme.fontFamily
    }

    ListModel {
        id: plain

        ListElement { uri: "one"; name: "One" }
        ListElement { uri: "two"; name: "Two" }
        ListElement { uri: "three"; name: "Three" }
    }

    initialPage: Component {
        Page { }
    }

    function near(a, b, what) {
        return Check.that(Math.abs(a - b) < 0.01, what + ": " + a + " != " + b)
    }

    function all(root, name) {
        return Find.named(root, name)
    }

    function named(root, name) {
        var found = all(root, name)
        return Check.that(found.length === 1, "one item called " + name + ": " + found.length) ? found[0] : null
    }

    function viewOf(page) {
        var views = Find.all(page, function (x) { return x.runAction !== undefined && x.startSelection !== undefined })
        return Check.that(views.length === 1, "one folder view: " + views.length) ? views[0] : null
    }

    function uriOf(depth) {
        return docs + names.slice(0, depth).join("/")
    }

    function settled() {
        return !pageStack.busy
    }

    function tap(item) {
        tools.mouse(item, "press", item.width / 2, item.height / 2)
        tools.mouse(item, "release", item.width / 2, item.height / 2)
    }

    function makeFolders() {
        for (var depth = 0; depth < names.length; ++depth) {
            maker.uri = uriOf(depth)
            maker.createFolder(names[depth])
            var made = uriOf(depth + 1)
            Check.waitFor(tools.pump, function () { return maker.indexOf(made) >= 0 }, "folder " + made)
        }
    }

    function stepsOf(root) {
        return all(root, "crumb")
    }

    function widthsOf(steps) {
        var widths = []
        for (var i = 0; i < steps.length - 1; ++i)
            widths.push(steps[i].crumbWidth)
        return widths
    }

    function shown(steps) {
        var out = []
        for (var i = 0; i < steps.length; ++i) {
            if (steps[i].visible)
                out.push(steps[i].name)
        }
        return out
    }

    function laidOut(steps, row, start, what) {
        var x = start
        for (var i = 0; i < steps.length; ++i) {
            if (!steps[i].visible)
                continue
            Check.same(steps[i].x, x, what + ": " + steps[i].name + " starts where the one before ends")
            x += steps[i].width
        }
        Check.same(row.width, x, what + ": the path ends with its last folder")
    }

    function pulleyEntry(page, name) {
        var menus = Find.pulleys(page)
        if (!Check.that(menus.length === 1, "one pulley: " + menus.length))
            return null
        var menu = menus[0]
        menu.active = true
        var kids = menu._contentColumn.children
        var out = null
        for (var i = 0; i < kids.length; ++i) {
            if (kids[i].objectName === name)
                out = { "item": kids[i], "shown": kids[i].visible }
        }
        menu.active = false
        return out
    }

    function rowsOf(menu) {
        return Find.all(menu, function (x) { return x.hasOwnProperty("__silica_menuitem") })
    }

    function texts(rows) {
        return rows.map(function (row) { return row.text })
    }

    function tapRow(menu, row) {
        var at = row.mapToItem(menu, row.width / 2, row.height / 2)
        tools.mouse(menu, "press", at.x, at.y)
        tools.mouse(menu, "release", at.x, at.y)
    }

    function openFolded(root) {
        tap(named(root, "crumbDots"))
        var menu = named(root, "crumbMenu")
        if (menu)
            Check.waitFor(tools.pump, function () { return menu.active && menu._expanded }, "the folded folders to open")
        return menu
    }

    function checkFolding() {
        deep.uri = uriOf(5)
        var page = pageStack.push(benchPage, {}, PageStackAction.Immediate)
        var host = named(page, "bench")
        var crumbs = host.crumbs
        var row = named(host, "crumbRow")
        var home = named(host, "crumbHome")
        var dots = named(host, "crumbDots")
        var separator = named(host, "crumbSeparator")
        var title = named(host, "crumbTitle")
        var steps = stepsOf(host)
        if (!Check.same(steps.length, 6, "a crumb per step of the path"))
            return
        var setRoom = function (room) {
            crumbs.width = room + title.implicitWidth + crumbs.reserve
        }
        var widths = widthsOf(steps)
        var sep = separator.width
        var fitting = function (folded) {
            return PathFold.tailWidth(widths, sep, folded)
        }
        Check.that(home.width > dots.width + 1 && widths[0] > 0, "crumbs have a width, the house more than the dots: " + home.width + " " + dots.width + " " + widths)
        Check.same(crumbs.reserve, dots.width + sep + Theme.paddingMedium, "kept free of the name: the dots and their separator")
        var house = named(host, "crumbHouse")
        Check.that(String(house.source).indexOf("/qml/icons/lautta.svg?stroke=") > 0, "the way home is Lautta's glyph: " + house.source)
        var houseAt = fitting(0) + home.width - dots.width

        Check.same(title.text, "Here", "the line ends with the folder's name")
        Check.same([title.font.pixelSize, title.font.family], [separator.font.pixelSize, separator.font.family], "name and path are one size")
        Check.same(title.y, separator.y, "on one line")
        Check.that(Qt.colorEqual(title.color, Theme.highlightColor) && !Qt.colorEqual(separator.color, title.color), "its colour sets the name apart: " + title.color)
        Check.same(title.truncationMode, TruncationMode.Fade, "a long name fades out")
        var capMiddle = Theme.paddingLarge + stockTitle.ascent - stockTitle.tightBoundingRect("H").height / 2
        Check.that(Math.abs(title.y + title.baselineOffset - lineText.tightBoundingRect("H").height / 2 - capMiddle) <= 0.5,
               "its capitals stand around the middle of a stock title's capitals: " + title.y + " " + title.baselineOffset + " " + capMiddle)
        Check.that(Math.abs(house.y + house.height / 2 - capMiddle) <= 0.5, "and so does the house: " + house.y + " " + house.height + " " + capMiddle)

        setRoom(houseAt + 0.5)
        Check.same(title.width, title.implicitWidth, "the name shows whole")
        Check.same(title.x + title.width, crumbs.width, "at the line's end")
        Check.that(home.visible && !dots.visible, "room for the house and every folder: the house leads, no dots")
        Check.same(crumbs.folded, 0, "nothing folded")
        Check.same(shown(steps), ["Documents", "Crumbs", "Alpha", "Beta", "Gamma"], "every folder above shows, the folder itself is the line's name")
        near(row.mapToItem(crumbs, row.width, 0).x, title.x - Theme.paddingMedium, "the path ends beside the name")
        near(row.mapToItem(crumbs, 0, 0).x, 0.5, "and starts where the line starts")
        Check.same(separator.x, home.width, "a separator follows the house")
        laidOut(steps, row, home.width + sep, "all shown")
        tap(home)
        Check.same(host.homes, 1, "a tap on the house goes home")
        Check.same(host.picked.length, 0, "and picks no folder")

        setRoom(houseAt - 0.5)
        Check.that(!home.visible && dots.visible, "a little short: the dots take the house's place")
        Check.same(crumbs.folded, 0, "every folder still fits")
        Check.same(shown(steps), ["Documents", "Crumbs", "Alpha", "Beta", "Gamma"], "and shows")
        Check.same(dots.x, 0, "the dots lead")
        Check.same(separator.x, dots.width, "a separator follows them")
        laidOut(steps, row, dots.width + sep, "dots first")

        setRoom(houseAt + 100)
        crumbs.homeInset = Theme.paddingMedium + 99.5
        Check.that(home.visible && !dots.visible, "the house may stand where the part kept clear of it ends")
        crumbs.homeInset = Theme.paddingMedium + 100.5
        Check.that(!home.visible && dots.visible, "a little into it: no house")
        Check.same(crumbs.folded, 0, "the folders stay")
        crumbs.homeInset = 0
        Check.that(home.visible, "nothing to keep clear: the house is back")

        setRoom(fitting(0) - 1)
        Check.same(crumbs.folded, 1, "one pixel short for the folders: the farthest folds")
        Check.that(!home.visible && dots.visible, "behind the dots")
        Check.same(shown(steps), ["Crumbs", "Alpha", "Beta", "Gamma"], "the rest shows")

        setRoom(fitting(3))
        Check.same(crumbs.folded, 3, "narrower: more fold")
        Check.same(shown(steps), ["Beta", "Gamma"], "the nearest stay")
        laidOut(steps, row, dots.width + sep, "folded")
        near(row.mapToItem(crumbs, 0, 0).x, 0, "the path starts where the line starts")

        setRoom(0)
        Check.same(crumbs.folded, 5, "no room beside the name: all fold")
        Check.same(shown(steps), [], "no folder shows")
        Check.same(row.width + Theme.paddingMedium, crumbs.reserve, "the dots fill exactly what was kept free")
        Check.same(title.width, title.implicitWidth, "the name still shows whole")

        crumbs.width = crumbs.reserve + title.implicitWidth / 2
        near(title.width, title.implicitWidth / 2, "a name too long for the line is cut, the dots keep their room")
        near(row.mapToItem(crumbs, 0, 0).x, 0, "at the line's start")
        Check.same(crumbs.folded, 5, "and every folder stays folded")

        crumbs.pathShown = false
        Check.that(!row.visible, "no path asked for: none shows")
        Check.same(crumbs.reserve, 0, "and no room is kept for it")
        near(title.width, Math.min(title.implicitWidth, crumbs.width), "the name takes the line")
        crumbs.pathShown = true
        Check.that(row.visible, "the path comes back")

        setRoom(fitting(3))
        tap(steps[4].children[0])
        Check.same(host.picked, [uriOf(4)], "a tap on a folder picks it")
        Check.same(host.homes, 1, "and does not go home")

        var bare = host.height
        var menu = openFolded(host)
        if (!menu)
            return
        Check.that(menu.parent === host, "the menu hangs under the header")
        Check.same(menu.height, 2 * Theme.itemSizeSmall, "no more rows than fit below")
        Check.same(host.height, bare + menu.height, "the header grows by the menu")
        var rows = rowsOf(menu)
        Check.same(texts(rows), ["Alpha", homeRow], "the nearest folded folder, then the way home")
        tapRow(menu, rows[0])
        Check.same(host.picked.length, 1, "nothing is picked while the menu is still open")
        Check.waitFor(tools.pump, function () { return host.picked.length === 2 }, "the pick once the menu closed")
        Check.same(host.picked[1], uriOf(2), "the row's folder is picked")
        Check.same(host.homes, 1, "not home")
        Check.waitFor(tools.pump, function () { return host.height === bare && !menu.active }, "the header to shrink back")

        setRoom(houseAt + 0.5)
        deep.uri = uriOf(1)
        steps = stepsOf(host)
        Check.same(steps.length, 2, "another path: its crumbs")
        Check.same(crumbs.folded, 0, "folded anew for the new path")
        Check.same(shown(steps), ["Documents"], "the one folder above")
        Check.that(home.visible, "with room, the house leads")
        deep.uri = docs
        Check.same(shown(stepsOf(host)), [], "a place's top folder: no folder above")
        Check.that(home.visible && !dots.visible, "the house alone")
        setRoom(0)
        Check.that(!home.visible && dots.visible, "a top folder whose name takes the line: dots, no house")
        Check.same(row.width + Theme.paddingMedium, crumbs.reserve, "in the room kept free")

        crumbs.pathModel = plain
        steps = stepsOf(host)
        widths = widthsOf(steps)
        setRoom(fitting(0))
        Check.same(crumbs.folded, 0, "another model: room for all its folders")
        plain.setProperty(0, "name", "A longer name")
        Check.that(steps[0].crumbWidth > widths[0], "a longer name makes a wider crumb: " + steps[0].crumbWidth + " vs " + widths[0])
        Check.same(crumbs.folded, 1, "and the path folds anew")
        Check.same(shown(steps), ["Two"], "the nearest still shows")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function goHomeFrom(host, rowTexts, what) {
        var bare = host.height
        var menu = openFolded(host)
        if (!menu)
            return
        var rows = rowsOf(menu)
        if (!Check.same(texts(rows), rowTexts, what))
            return
        tapRow(menu, rows[rows.length - 1])
        Check.same(host.homes, 0, what + ": nothing happens while the menu is still open")
        Check.waitFor(tools.pump, function () { return host.homes === 1 }, what + ": going home once the menu closed")
        Check.same(host.picked, [], what + ": the home row picks no folder")
        Check.waitFor(tools.pump, function () { return host.height === bare && !menu.active }, what + ": the header to shrink back")
    }

    function checkHomeRow() {
        deep.uri = uriOf(5)
        var page = pageStack.push(benchPage, { "most": 8 }, PageStackAction.Immediate)
        var host = named(page, "bench")
        host.crumbs.width = PathFold.tailWidth(widthsOf(stepsOf(host)), named(host, "crumbSeparator").width, 3)
                            + named(host, "crumbTitle").implicitWidth + host.crumbs.reserve
        Check.same(host.crumbs.folded, 3, "three folders fold")
        goHomeFrom(host, ["Alpha", "Crumbs", "Documents", homeRow], "room below: every folded folder, nearest first, home last")
        pageStack.pop(null, PageStackAction.Immediate)

        deep.uri = docs
        page = pageStack.push(benchPage, { "most": 8 }, PageStackAction.Immediate)
        host = named(page, "bench")
        host.crumbs.width = host.crumbs.reserve
        Check.that(named(host, "crumbDots").visible, "a top folder whose name takes the line: dots")
        goHomeFrom(host, [homeRow], "their menu holds the way home alone")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function open(uri, immediate) {
        pageStack.push(folderPage, { "uri": uri }, immediate ? PageStackAction.Immediate : PageStackAction.Animated)
        Check.waitFor(tools.pump, settled, "the page of " + uri)
        return pageStack.currentPage
    }

    function pickFolded(page, name) {
        var menu = openFolded(page)
        if (!menu)
            return
        var rows = rowsOf(menu).filter(function (row) { return row.text === name })
        if (!Check.same(rows.length, 1, "one folded folder called " + name))
            return
        tapRow(menu, rows[0])
        Check.waitFor(tools.pump, function () { return pageStack.currentPage !== page && settled() }, "the tap on " + name + " to leave the page")
    }

    function checkWalkedDown() {
        var start = pageStack.currentPage
        var pages = [start]
        for (var depth = 1; depth <= 5; ++depth)
            pages.push(open(uriOf(depth), depth === 1))
        Check.same(pageStack.depth, 6, "walked down five folders")
        Check.same(pages[5].trail, [docs, uriOf(1), uriOf(2), uriOf(3), uriOf(4), uriOf(5)], "a folder page knows its path")

        var view = viewOf(pages[5])
        var header = named(view, "folderHeader")
        var bar = named(view, "folderPageHeader")
        var crumbs = named(view, "folderCrumbs")
        Check.same(named(view, "crumbTitle").text, longName, "the header names the folder")
        Check.same(bar.leftMargin, Theme.itemSizeSmall, "the line starts right of where a tap goes a page back")
        Check.same(crumbs.homeInset, view.width / 4 - Theme.itemSizeSmall, "the house keeps out of the page's left quarter")
        Check.same(crumbs.folded, 5, "the name takes the whole header: every folder above folds")
        Check.that(!named(view, "crumbHome").visible, "and the house with them")
        var bare = header.height
        var listAt = view.flickable.y
        var menu = openFolded(pages[5])
        if (!menu)
            return
        Check.same(texts(rowsOf(menu)), ["Gamma", homeRow], "the nearest folded folder that fits the page, then the way home")
        Check.same(header.height, bare + menu.height, "the folder's header grows by the menu")
        Check.same(view.flickable.y, listAt + menu.height, "and the content moves down with it")
        Check.same(menu.mapToItem(view, 0, 0).y, bar.height, "the menu opens right under the name")
        Check.same(menu.width, view.width, "over the page's whole width")
        tapRow(menu, rowsOf(menu)[0])
        Check.waitFor(tools.pump, function () { return pageStack.currentPage !== pages[5] && settled() }, "the tap on Gamma to leave the page")
        Check.that(pageStack.currentPage === pages[4], "a tap on a folder walked through goes back to its page")
        Check.same(pageStack.depth, 5, "the page above it is gone")

        named(pages[4], "folderCrumbs").picked(uriOf(1))
        Check.waitFor(tools.pump, function () { return pageStack.currentPage !== pages[4] && settled() }, "the pick of Crumbs to leave the page")
        Check.that(pageStack.currentPage === pages[1], "further up: that folder's page")
        Check.same(pageStack.depth, 2, "nothing left above it")

        for (depth = 2; depth <= 4; ++depth)
            open(uriOf(depth), false)
        var top = open(uriOf(5), false)
        Check.same(pageStack.depth, 6, "walked down again")
        pickFolded(top, homeRow)
        Check.that(pageStack.currentPage === start, "the way home goes back to the first page")
        Check.same(pageStack.depth, 1, "all folder pages are gone")
    }

    function checkEnteredDeep() {
        var start = pageStack.currentPage
        var entered = open(uriOf(5), true)
        pickFolded(entered, "Gamma")
        var gamma = pageStack.currentPage
        Check.that(gamma !== entered && gamma !== start, "a folder not walked through gets a page")
        Check.same(gamma.trail, [docs, uriOf(1), uriOf(2), uriOf(3), uriOf(4)], "of that folder")
        Check.same(pageStack.depth, 2, "in place of the page left")
        Check.that(pageStack.previousPage(gamma) === start, "back from it goes where the old page went back to")

        var top = open(uriOf(5), false)
        Check.same(pageStack.depth, 3, "a folder further down")
        named(top, "folderCrumbs").picked(uriOf(1))
        Check.waitFor(tools.pump, function () { return pageStack.currentPage !== top && settled() }, "the pick of Crumbs to leave the page")
        var crumbsPage = pageStack.currentPage
        Check.same(crumbsPage.trail, [docs, uriOf(1)], "a folder above all open pages gets a page")
        Check.same(pageStack.depth, 2, "in place of every page inside it")
        Check.that(pageStack.previousPage(crumbsPage) === start, "back goes to the first page")

        var only = open(uriOf(5), false)
        named(only, "folderCrumbs").home()
        Check.waitFor(tools.pump, function () { return pageStack.currentPage !== only && settled() }, "going home from two pages up")
        Check.that(pageStack.currentPage === start, "home skips every page between")
    }

    function checkFavourite() {
        var page = open(uriOf(2), true)
        var view = viewOf(page)
        var entry = pulleyEntry(page, "folderMenuFavourite")
        if (!view || !entry)
            return
        var item = entry.item
        Check.that(entry.shown, "the folder pulley offers Add to favourites")
        Check.same(item.text, "lautta-dir-act-favourite", "under its usual name")
        view.startSelection()
        Check.that(!pulleyEntry(page, "folderMenuFavourite").shown, "not while selecting")
        view.endSelection()
        item.clicked()
        Check.waitFor(tools.pump, function () { return pageStack.currentPage !== page && settled() }, "the favourite page")
        var favourite = pageStack.currentPage
        Check.same(favourite.uri, uriOf(2), "the favourite is the open folder")
        Check.that(favourite.isDir === true, "as a folder")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    Component.onCompleted: {
        makeFolders()
        checkFolding()
        checkHomeRow()
        checkWalkedDown()
        checkEnteredDeep()
        checkFavourite()
        reachedEnd = true
    }

    Component {
        id: folderPage

        DirectoryPage { }
    }

    Component {
        id: benchPage

        Page {
            property int most: 2

            Item {
                id: host

                property alias crumbs: crumbs
                property var picked: []
                property int homes

                objectName: "bench"
                x: parent.width / 4
                y: parent.height / 2
                width: 10 * parent.width
                height: Theme.itemSizeLarge + crumbs.menuHeight
                scale: 0.05
                transformOrigin: Item.TopLeft

                PathCrumbs {
                    id: crumbs

                    anchors.right: parent.right
                    height: Theme.itemSizeLarge
                    pathModel: deep
                    title: "Here"
                    titleTop: Theme.paddingLarge
                    menuHost: host
                    menuMost: most
                    onPicked: host.picked = host.picked.concat([uri])
                    onHome: host.homes++
                }
            }
        }
    }
}
