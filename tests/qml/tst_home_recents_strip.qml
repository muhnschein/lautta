// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "../../qml/components/home/HomeText.js" as HomeText
import "../../qml/components/viewers/ViewerImage.js" as ViewerImage
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: win

    readonly property string file: "lautta://user-documents/strip-notes.md"
    readonly property string photo: "lautta://user-pictures/IMG_2041.jpg"
    property var prefetch: null
    property var fetched: []
    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property var home
    property var removed: []

    ViewerTools { id: tools }

    Connections {
        target: win.prefetch
        onSourceChanged: win.fetched.push(String(win.prefetch.source))
    }

    QtObject {
        id: store

        function remove(id) {
            win.removed.push(id)
        }
    }

    initialPage: homePage

    Component {
        id: homePage

        HomePage {
            id: page

            Component.onCompleted: win.home = page
            recentsStore: store
            deviceFree: 42000000000
            deviceTotal: 128000000000
            listModel: ListModel {
                ListElement { section: "recents"; uri: ""; name: ""; kind: "recent-strip"; icon: ""; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: ""; place: ""; provider: ""; host: ""; free: -1; total: -1; fs: ""; drive: ""; tiles: "[{\"id\":7,\"uri\":\"lautta://user-pictures/IMG_2041.jpg\",\"name\":\"a\",\"kind\":\"previewed\",\"category\":\"image\",\"mimeType\":\"image/jpeg\",\"thumbnailSource\":\"\"},{\"id\":8,\"uri\":\"lautta://user-documents/strip-notes.md\",\"name\":\"strip-notes.md\",\"kind\":\"opened\",\"category\":\"text\",\"mimeType\":\"text/markdown\",\"thumbnailSource\":\"\",\"textThumb\":true,\"textMono\":false,\"typeIcon\":\"types/markdown\"},{\"id\":9,\"uri\":\"lautta://user-pictures/sent.jpg\",\"name\":\"A name far too long for one tile.jpg\",\"kind\":\"transferred\",\"category\":\"image\",\"mimeType\":\"image/jpeg\",\"thumbnailSource\":\"\"},{\"id\":10,\"uri\":\"lautta://user-pictures/older.jpg\",\"name\":\"older.jpg\",\"kind\":\"previewed\",\"category\":\"image\",\"mimeType\":\"image/jpeg\",\"thumbnailSource\":\"\"}]" }
                ListElement { section: "favourites"; uri: "lautta://user-documents/Uni"; name: "Thesis"; kind: "favourite"; icon: "image://theme/icon-m-favorite"; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "1"; place: "Documents › Uni"; provider: ""; host: ""; free: -1; total: -1; fs: ""; drive: ""; tiles: "" }
                ListElement { section: "device"; uri: "lautta://user-documents/"; name: "Documents"; kind: "folder"; icon: "file-folder"; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "user-documents"; place: ""; provider: ""; host: ""; free: -1; total: -1; fs: ""; drive: ""; tiles: "" }
                ListElement { section: "volumes"; uri: "lautta://vol-SD/"; name: "SD card"; kind: "volume"; icon: "image://theme/icon-m-sd-card"; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "vol-SD"; place: ""; provider: ""; host: ""; free: 62500000000; total: 128000000000; fs: "exFAT"; drive: ""; tiles: "" }
            }
        }
    }

    function fail(what) {
        console.error("FAILED: " + what)
        scenarioRunning = false
    }

    function list() {
        var views = Find.lists(home)
        if (views.length === 0)
            return null
        views[0].cacheBuffer = 100000
        views[0].forceLayout()
        return views[0]
    }

    function rowAt(index) {
        var view = list()
        if (!view)
            return null
        view.currentIndex = index
        return view.currentItem
    }

    function left(item, within) {
        return Math.round(item.mapToItem(within, 0, 0).x)
    }

    function top(item, within) {
        return Math.round(item.mapToItem(within, 0, 0).y)
    }

    function label(text) {
        var found = Find.all(list().contentItem, function(x) { return x.visible && x.font !== undefined && x.text === text })
        return found.length === 1 ? found[0] : null
    }

    function checkTiles(row) {
        var tiles = Find.named(row, "recentTile")
        var names = Find.named(row, "recentTileName").map(function(x) { return x.text }).join("|")
        if (!Check.that(tiles.length === 3 && names === "a|strip-notes.md|A name far too long for one tile.jpg",
                    "of more recents three are tiles, with their names: " + tiles.length + " " + names))
            return
        var all = Find.named(row, "allRecents")
        if (!Check.that(all.length === 1 && Find.all(all[0], function(x) { return x.text === "lautta-home-all-recents" }).length === 1,
                    "a fourth tile says All recents"))
            return
        var cells = tiles.concat(all)
        Check.that(left(cells[0], row) === Math.round(Theme.horizontalPageMargin), "tiles start at the page margin: " + left(cells[0], row))
        for (var i = 1; i < cells.length; ++i) {
            Check.that(cells[i].width === cells[0].width && cells[i].height === cells[0].height, "tile " + i + " is as large as the first")
            Check.that(left(cells[i], row) === Math.round(left(cells[i - 1], row) + cells[0].width + Theme.paddingSmall),
                   "tile " + i + " follows the one before it")
        }
        var side = Math.floor((Math.min(Screen.width, Screen.height) - 2 * Theme.horizontalPageMargin - 3 * Theme.paddingSmall) / 4)
        Check.that(cells[0].width === side && side > 0, "four tiles fill a portrait screen between its margins: " + cells[0].width + ", not " + side)
        Check.that(row.contentHeight >= cells[0].height && cells[0].height > cells[0].width, "the row holds tile and name")
        var longName = Find.named(tiles[2], "recentTileName")[0]
        Check.that(longName.width === tiles[2].width && longName.implicitWidth > longName.width && longName.horizontalAlignment === Text.AlignLeft,
               "a long name is cut at its tile, starting at its left")
        Check.that(longName.elide === Text.ElideMiddle && longName.truncated, "a long name loses its middle to an ellipsis")
        var shortName = Find.named(tiles[0], "recentTileName")[0]
        Check.that(shortName.implicitWidth <= shortName.width && shortName.horizontalAlignment === Text.AlignHCenter, "a short name sits in the middle")
        var glyphs = tiles.map(function(t) { return Find.named(t, "fileGlyph")[0] })
        Check.that(glyphs.every(function(g) { return g && g.status === Image.Ready }) && glyphs[0].visible && glyphs[2].visible
               && String(glyphs[0].source) !== String(glyphs[1].source),
               "without thumbnail or first lines a tile draws its type's glyph: " + glyphs.map(function(g) { return g ? g.source : "none" }).join(", "))
        Check.that(row.menu !== null && !row.plain, "the tiles row is no plain row")
        var depth = pageStack.depth
        row.clicked(null)
        Check.that(pageStack.depth === depth && !pageStack.busy, "a tap beside the tiles opens nothing")
    }

    function checkSections() {
        var view = list()
        var recents = label("lautta-home-recents")
        var favourites = label("lautta-home-section-favourites")
        if (!Check.that(recents !== null && favourites !== null, "sections Recents and Favourites have their headers"))
            return
        Check.that(top(recents, view.contentItem) < top(rowAt(0), view.contentItem)
               && top(rowAt(0), view.contentItem) < top(favourites, view.contentItem),
               "Recents and its tiles come before Favourites")
    }

    function shownSpace() {
        return Find.named(list().contentItem, "deviceSpace").filter(function(x) { return x.visible })
    }

    function checkSpace() {
        var view = list()
        var space = shownSpace()
        var device = label("lautta-home-section-device")
        if (!Check.that(space.length === 1 && device !== null, "one section header tells free space: " + space.length))
            return
        Check.that(space[0].text === HomeText.volumeLine(42000000000, 128000000000, "") && space[0].text.length > 0,
               "it reads as a volume's line: " + space[0].text)
        Check.that(left(space[0], view.contentItem) === Math.round(Theme.horizontalPageMargin), "it starts at the page margin")
        var sizes = [[104300000000, "97 GB"], [128000000000, "119 GB"], [10737418240, "10 GB"], [10694468567, "10 GB"],
                     [10400000000, "9.7 GB"], [9400000000, "8.8 GB"], [999000000, "953 MB"], [1500000, "1.4 MB"]]
        for (var i = 0; i < sizes.length; ++i)
            Check.that(HomeText.space(sizes[i][0]) === sizes[i][1],
                   "space reads whole from 10 of its unit up, with a decimal below: " + HomeText.space(sizes[i][0]) + " for " + sizes[i][1])
        Check.that(HomeText.volumeLine(42000000000, 128000000000, "exFAT")
               === qsTrId("lautta-home-volume-free").arg(HomeText.space(42000000000)) + " · exFAT",
               "a volume's line tells free space only, not size: " + HomeText.volumeLine(42000000000, 128000000000, "exFAT"))
        Check.that(HomeText.volumeLine(-1, 128000000000, "") === "119 GB" && HomeText.volumeLine(-1, 128000000000, "exFAT") === "119 GB · exFAT",
               "a volume's size reads that way: " + HomeText.volumeLine(-1, 128000000000, "exFAT"))
        Check.that(top(space[0], view.contentItem) > Math.round(device.mapToItem(view.contentItem, 0, device.baselineOffset).y),
               "it stands below On this device")
        Check.that(Math.abs(space[0].mapToItem(view.contentItem, space[0].width, 0).x - device.mapToItem(view.contentItem, device.width, 0).x) < 1
               && space[0].horizontalAlignment === Text.AlignRight,
               "right-aligned under the section's name: " + space[0].mapToItem(view.contentItem, space[0].width, 0).x + " "
               + device.mapToItem(view.contentItem, device.width, 0).x)
        Check.that(space[0].font.pixelSize < device.font.pixelSize, "smaller than the section's name")
        Check.that(space[0].y + space[0].height < space[0].parent.height,
               "the section header grows to hold it: " + (space[0].y + space[0].height) + " in " + space[0].parent.height)
        home.deviceTotal = -1
        Check.that(shownSpace().length === 0, "unknown space shows nothing")
        home.deviceTotal = 0
        Check.that(shownSpace().length === 0, "space not asked yet shows nothing")
        home.deviceTotal = 128000000000
        Check.that(shownSpace().length === 1, "known space shows again")
    }

    function lit(row) {
        return Find.named(row, "recentTile").map(function(t) { return t.lit ? t.tile.id : 0 }).join(",")
    }

    function checkPrefetch(row) {
        var tiles = Find.named(row, "recentTile")
        prefetch = Find.named(home, "viewerPrefetch")[0] || null
        if (!Check.that(prefetch !== null, "Home has a prefetch"))
            return
        touch(tiles[2], false)
        Check.that(fetched.length === 0, "a transferred photo's tile starts no decode: " + JSON.stringify(fetched))
        touch(tiles[0], false)
        Check.that(fetched.length === 2 && fetched[0] === String(ViewerImage.source(photo)) && fetched[1] === "",
               "finger down on a photo's tile starts its decode, a scroll drops it: " + JSON.stringify(fetched))
        fetched = []
        touch(tiles[0], true)
    }

    function touch(tile, stay) {
        tools.mouse(tile, "press", tile.width / 2, tile.height / 2)
        if (!stay)
            letGo(tile)
    }

    function letGo(tile) {
        var view = list()
        var at = view.contentY
        var y = tile.height / 2
        for (var i = 1; i <= 4; ++i)
            tools.mouse(tile, "move", tile.width / 2, y + i * Theme.startDragDistance)
        tools.mouse(tile, "release", tile.width / 2, y + 4 * Theme.startDragDistance)
        view.cancelFlick()
        view.contentY = at
    }

    function holdTile(row) {
        var tiles = Find.named(row, "recentTile")
        Check.that(lit(row) === "0,0,0", "no tile is lit at rest: " + lit(row))
        tiles[1].pressAndHold(null)
        Check.that(fetched.length === 2 && fetched[1] === "" && prefetch.status !== Image.Ready,
               "a hold drops the decode: " + JSON.stringify(fetched))
        tools.mouse(tiles[0], "move", -Theme.paddingSmall, tiles[0].height / 2)
        tools.mouse(tiles[0], "release", -Theme.paddingSmall, tiles[0].height / 2)
        if (!Check.that(row.menuOpen, "a long press on a tile opens a menu"))
            return
        var items = Find.all(row.openMenu(), function(x) { return x.__silica_menuitem !== undefined && x.visible })
        if (!Check.that(items.length === 1 && items[0].text === "lautta-recents-remove",
                    "the menu removes from recents: " + items.map(function(x) { return x.text }).join(",")))
            return
        Check.that(lit(row) === "0,8,0", "the pressed tile alone is lit: " + lit(row))
        items[0].clicked()
        Check.that(win.removed.join(",") === "8", "the pressed tile's recent is removed: [" + win.removed.join(",") + "]")
        row.closeMenu()
    }

    function preview(row) {
        var tile = Find.named(row, "recentTile")[1]
        var label = tile ? Find.named(tile, "textPreview")[0] : null
        return label && label.visible ? label.text : ""
    }

    function checkTextThumb(row) {
        var tiles = Find.named(row, "recentTile")
        Check.that(preview(row).indexOf("# Title\n") === 0, "a text tile shows its first lines: " + JSON.stringify(preview(row)))
        var type = Find.named(tiles[1], "typeIcon")[0]
        Check.that(type && type.icon === "types/markdown" && type.status === Image.Ready, "with its type's icon")
        Check.that(!Find.named(tiles[1], "fileGlyph")[0].visible, "and no glyph")
        Check.that(Find.named(tiles[0], "textPreview").length === 0 && Find.named(tiles[2], "textPreview").length === 0,
               "a tile that is no text has no lines")
    }

    function next() {
        step++
        waited = 0
    }

    Timer {
        interval: 100
        repeat: true
        running: win.scenarioRunning
        onTriggered: {
            if (++win.waited > 100)
                return win.fail("step " + win.step + " timed out: depth " + pageStack.depth + (pageStack.busy ? ", busy" : "")
                                + ", page " + pageStack.currentPage)
            var row = win.home && win.home.status === PageStatus.Active && !pageStack.busy ? win.rowAt(0) : null
            var page = pageStack.currentPage
            switch (win.step) {
            case 0:
                if (!row || !row.strip || Find.named(row, "recentTile").length === 0)
                    break
                if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), win.file)
                        || !tools.installFixture(Qt.resolvedUrl("host/fixtures/camera.jpg"), win.photo))
                    return win.fail("fixture")
                pageStack.replace(homePage, {}, PageStackAction.Immediate)
                win.next()
                break
            case 1:
                if (!row || win.preview(row) === "")
                    break
                win.checkTextThumb(row)
                win.checkTiles(row)
                win.checkSections()
                win.checkSpace()
                win.checkPrefetch(row)
                win.holdTile(row)
                win.next()
                break
            case 2:
                if (!row || row.menuOpen)
                    break
                Check.that(win.lit(row) === "0,0,0", "the menu closed, no tile stays lit: " + win.lit(row))
                Find.named(row, "recentTile")[1].clicked(null)
                win.next()
                break
            case 3:
                if (pageStack.busy || !page || page.uri !== win.file)
                    break
                Check.that(String(page).indexOf("MarkdownViewer") === 0, "an opened file's tile opens the file: " + page)
                pageStack.pop(null, PageStackAction.Immediate)
                win.next()
                break
            case 4:
                if (!row || pageStack.depth !== 1)
                    break
                Find.named(row, "recentTile")[2].clicked(null)
                win.next()
                break
            case 5:
                if (pageStack.busy || !page || page.uri !== App.parentUri(win.photo))
                    break
                Check.that(String(page).indexOf("DirectoryPage") === 0, "a transferred file's tile opens its folder: " + page)
                pageStack.pop(null, PageStackAction.Immediate)
                win.next()
                break
            case 6:
                if (!row || pageStack.depth !== 1)
                    break
                Find.named(row, "allRecents")[0].clicked(null)
                win.next()
                break
            case 7:
                if (pageStack.busy || !page || page.recentsOn === undefined)
                    break
                Check.that(win.removed.join(",") === "8", "nothing else was removed: [" + win.removed.join(",") + "]")
                win.reachedEnd = true
                win.scenarioRunning = false
                break
            }
        }
    }
}
