// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/cover"
import "../../qml/pages"
import "../../qml/viewers"
import "wait.js" as Wait
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: win

    property bool scenarioRunning: true
    property bool scenarioStarted
    property bool reachedEnd
    readonly property string base: "lautta://user-documents/Cover121/"
    readonly property var files: ["a.md", "b.md", "c.md", "d.md", "e.md", "f.md", "g.md", "h.md", "i.md", "j.md", "photo.jpg"]
    property var home
    property bool stuck

    ViewerTools { id: tools }
    DirectoryModel { id: documents; uri: "lautta://user-documents/" }
    DirectoryModel { id: folder }

    Item {
        id: frame

        width: 10 * Theme.paddingLarge
        height: 16 * Theme.paddingLarge

        CoverPage {
            id: cover

            anchors.fill: parent
            live: false
            appActive: true
        }
    }

    Item {
        width: Theme.coverSizeLarge.width
        height: Theme.coverSizeLarge.height

        TransferCover {
            id: tasks

            anchors.fill: parent
            activeCount: 0
            pausedCount: 0
            pendingCount: 0
            closing: false
            bytesDone: 0
            bytesTotal: 0
            rate: 0
        }
    }

    initialPage: Component {
        HomePage {
            id: homePage

            Component.onCompleted: win.home = homePage
            deviceFree: 42000000000
            deviceTotal: 128000000000
            listModel: ListModel {
                ListElement { section: "recents"; uri: ""; name: ""; kind: "recent-strip"; icon: ""; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: ""; place: ""; provider: ""; host: ""; free: -1; total: -1; fs: ""; drive: ""; tiles: "[{\"id\":7,\"uri\":\"lautta://user-pictures/a.jpg\",\"name\":\"a.jpg\",\"kind\":\"previewed\",\"category\":\"image\",\"mimeType\":\"image/jpeg\",\"thumbnailSource\":\"\"},{\"id\":8,\"uri\":\"lautta://user-documents/b.md\",\"name\":\"b.md\",\"kind\":\"opened\",\"category\":\"text\",\"mimeType\":\"text/markdown\",\"thumbnailSource\":\"\"},{\"id\":9,\"uri\":\"lautta://user-pictures/c.jpg\",\"name\":\"c.jpg\",\"kind\":\"transferred\",\"category\":\"image\",\"mimeType\":\"image/jpeg\",\"thumbnailSource\":\"\"},{\"id\":10,\"uri\":\"lautta://user-pictures/d.jpg\",\"name\":\"d.jpg\",\"kind\":\"previewed\",\"category\":\"image\",\"mimeType\":\"image/jpeg\",\"thumbnailSource\":\"\"},{\"id\":11,\"uri\":\"lautta://user-pictures/e.jpg\",\"name\":\"e.jpg\",\"kind\":\"previewed\",\"category\":\"image\",\"mimeType\":\"image/jpeg\",\"thumbnailSource\":\"\"}]" }
                ListElement { section: "favourites"; uri: "lautta://user-documents/Uni"; name: "Thesis"; kind: "favourite"; icon: "image://theme/icon-m-favorite"; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "1"; place: "Documents › Uni"; provider: ""; host: ""; free: -1; total: -1; fs: ""; drive: ""; tiles: "" }
                ListElement { section: "device"; uri: "lautta://user-documents/"; name: "Documents"; kind: "folder"; icon: "file-folder"; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "user-documents"; place: ""; provider: ""; host: ""; free: -1; total: -1; fs: ""; drive: ""; tiles: "" }
                ListElement { section: "volumes"; uri: "lautta://vol-USB/"; name: "USB stick"; kind: "volume"; icon: "image://theme/icon-m-usb"; status: "locked"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "vol-USB"; place: ""; provider: ""; host: ""; free: -1; total: 64000000000; fs: ""; drive: ""; tiles: "" }
                ListElement { section: "volumes"; uri: "lautta://vol-Odd/"; name: "Sizeless"; kind: "volume"; icon: "image://theme/icon-m-sd-card"; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "vol-Odd"; place: ""; provider: ""; host: ""; free: 0; total: 0; fs: "exFAT"; drive: ""; tiles: "" }
                ListElement { section: "volumes"; uri: "lautta://vol-SD/"; name: "SD card"; kind: "volume"; icon: "image://theme/icon-m-sd-card"; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "vol-SD"; place: ""; provider: ""; host: ""; free: 32000000000; total: 128000000000; fs: "exFAT"; drive: ""; tiles: "" }
                ListElement { section: "volumes"; uri: "lautta://vol-SD2/"; name: "Second card"; kind: "volume"; icon: "image://theme/icon-m-sd-card"; status: "ready"; attention: ""; connection: ""; connectionError: ""; colour: ""; itemId: "vol-SD2"; place: ""; provider: ""; host: ""; free: 1000; total: 2000; fs: "exFAT"; drive: ""; tiles: "" }
            }
        }
    }

    Component { id: folderPage; DirectoryPage {} }
    Component { id: plainDialog; Dialog {} }
    Component { id: lateCover; CoverPage { live: false; appActive: true } }
    Component { id: plainPage; Page {} }
    Component {
        id: slowPage

        Page {
            readonly property string coverKind: "grid"
            readonly property string coverTitle: "Slow"
            readonly property var coverModel: ListModel { property bool loading: true }
        }
    }
    Component { id: trashPage; TrashPage {} }
    Component { id: searchPage; SearchPage {} }
    Component { id: recentsPage; RecentsPage {} }
    Component { id: imageViewer; ImageViewer {} }
    Component { id: markdownViewer; MarkdownViewer {} }
    Component { id: mediaPlayer; MediaPlayer {} }
    Component { id: pdfViewer; PdfViewer {} }
    Component { id: textViewer; TextViewer {} }

    ListModel {
        id: recentRows

        ListElement { itemId: 1; uri: "lautta://user-documents/Cover121/a.md"; name: "a.md"; kind: "opened"; place: "Documents"; at: 0; dateGroup: "today" }
        ListElement { itemId: 2; uri: "lautta://user-documents/Cover121/photo.jpg"; name: "photo.jpg"; kind: "previewed"; place: "Documents"; at: 0; dateGroup: "today" }
    }

    ListModel {
        id: trashRows

        ListElement { trashId: "1"; name: "notes.md"; isDir: false; thumbnailSource: ""; mimeType: "text/markdown"; daysLeft: 20; dateGroup: "today"; folderName: "Documents"; folderUri: "lautta://user-documents/" }
        ListElement { trashId: "2"; name: "Old"; isDir: true; thumbnailSource: ""; mimeType: ""; daysLeft: 20; dateGroup: "today"; folderName: "Documents"; folderUri: "lautta://user-documents/" }
    }

    function waitFor(done, what) {
        stuck = stuck || !Wait.until(tools.pump, done, 20)
        return Check.that(!stuck, "timed out waiting for " + what)
    }

    function shown(item) {
        for (var x = item; x; x = x.parent) {
            if (!x.visible)
                return false
        }
        return true
    }

    function named(root, name) {
        var views = Find.all(root, function (x) { return x.forceLayout !== undefined })
        for (var i = 0; i < views.length; ++i)
            views[i].forceLayout()
        return Find.all(root, function (x) { return x.objectName === name && shown(x) }).sort(function (a, b) {
            var pa = a.mapToItem(root, 0, 0)
            var pb = b.mapToItem(root, 0, 0)
            return pa.y !== pb.y ? pa.y - pb.y : pa.x - pb.x
        })
    }

    function texts(root, name) {
        return named(root, name).map(function (x) { return x.text }).join("|")
    }

    function at(item) {
        var p = item.mapToItem(frame, 0, 0)
        return Math.round(p.x) + "," + Math.round(p.y)
    }

    function push(component, props) {
        var page = pageStack.push(component, props, PageStackAction.Immediate)
        waitFor(function () { return pageStack.currentPage === page && !pageStack.busy }, "page on top")
        return page
    }

    function popTo(depth) {
        while (pageStack.depth > depth) {
            var want = pageStack.depth - 1
            pageStack.pop(null, PageStackAction.Immediate)
            waitFor(function () { return pageStack.depth === want && !pageStack.busy }, "page gone")
        }
    }

    function makeFolder() {
        documents.createFolder("Cover121")
        if (!waitFor(function () { return documents.indexOf(base.replace(/\/$/, "")) >= 0 }, "the folder"))
            return false
        folder.uri = base
        folder.createFolder("Empty")
        folder.createFolder("Other")
        if (!waitFor(function () { return folder.count === 2 }, "its folders"))
            return false
        for (var i = 0; i < files.length; ++i) {
            var from = files[i] === "photo.jpg" ? "host/fixtures/photo.jpg" : "host/fixtures/doc.md"
            if (!Check.that(tools.installFixture(Qt.resolvedUrl(from), base + files[i]), "fixture " + files[i]))
                return false
        }
        return true
    }

    function checkAsleep() {
        Check.that(cover.kind === "home", "Home on top: its cover, not " + cover.kind)
        Check.that(named(frame, "coverGrid").length === 0 && named(frame, "coverLanes").length === 0,
               "nothing is built while the cover is out of sight")
        Check.that(texts(frame, "coverHeader") === "", "nor a header: " + texts(frame, "coverHeader"))
    }

    function listOf(items) {
        var out = []
        for (var i = 0; i < items.length; ++i)
            out.push(items[i])
        return out
    }

    function pose(lanes) {
        return [lanes.opacity, lanes.x, lanes.y].concat(listOf(lanes.children).map(function (l) {
            return [l.x, l.y, l.opacity, l.scale, l.rotation].join(":")
        })).join(" ")
    }

    function checkHome() {
        Check.that(named(frame, "coverHeader").length === 0, "Home's cover has no header")
        var lanes = named(frame, "coverLanes")
        if (!Check.that(lanes.length === 1, "Home's cover is the lanes: " + lanes.length))
            return
        Check.that(lanes[0].width === frame.width && lanes[0].height === frame.height && lanes[0].clip,
               "they fill the cover and stay inside it: " + lanes[0].width + "x" + lanes[0].height)
        Check.that(named(frame, "coverTile").length === 0 && named(frame, "fileGlyph").length === 0
               && named(frame, "textPreview").length === 0 && named(frame, "coverGrid").length === 0,
               "no recents, files or previews on it, though Home has recents")
        var faint = named(lanes[0], "lanesFaint")
        var lit = named(lanes[0], "lanesLit")
        if (!Check.that(faint.length === 1 && lit.length === 1, "two drawn layers: " + faint.length + " " + lit.length))
            return
        Check.that(String(faint[0].source).match(/cover\/lanes-faint\.svg$/) !== null && String(lit[0].source).match(/cover\/lanes-lit\.svg$/) !== null,
               "the prerendered lanes: " + faint[0].source + " " + lit[0].source)
        Check.that(String(faint[0].color) === String(Theme.primaryColor) && String(lit[0].color) === String(Theme.highlightColor),
               "faint lanes in primary, lit lanes in the ambience's highlight: " + faint[0].color + " " + lit[0].color)
        Check.that([faint[0], lit[0]].every(function (i) {
                   return i.width === frame.width && i.height === frame.height && i.x === 0 && i.y === 0
                       && i.sourceSize.width === Math.round(frame.width) && i.sourceSize.height === Math.round(frame.height)
                       && i.fillMode === Image.PreserveAspectCrop && i.status === Image.Ready && i.cache
               }), "both fill the cover, drawn at its size, ready, cached: " + lit[0].sourceSize + " " + lit[0].status)
        var layers = listOf(named(lanes[0], "lanesLayers")[0].children)
        Check.that(lit[0].z >= faint[0].z && layers.indexOf(lit[0]) > layers.indexOf(faint[0]) && layers.indexOf(faint[0]) >= 0,
               "lit lanes over faint ones")
        var shown = named(frame, "coverLanes")[0]
        cover.appActive = false
        cover.live = false
        Check.that(named(frame, "coverLanes").length === 1 && named(frame, "coverLanes")[0] === shown,
               "out of sight while another app is in front, the cover keeps what it drew")
        cover.live = true
        Check.that(named(frame, "coverLanes")[0] === shown, "back in sight, the same lanes, not drawn again")
        cover.live = false
        cover.appActive = true
        Check.that(named(frame, "coverLanes").length === 0, "back in Lautta, the hidden cover drops the lanes")
        cover.appActive = false
        Check.that(named(frame, "coverLanes").length === 0, "Lautta out of front without the cover in sight builds nothing")
        cover.appActive = true
        cover.live = true
        Check.that(named(frame, "coverLanes").length === 1 && named(frame, "coverLanes")[0] !== shown,
               "leaving Lautta builds the cover anew")
        cover.live = false
        Check.that(named(frame, "coverLanes").length === 0, "hidden cover drops the lanes")
        cover.live = true
        var shownAgain = named(frame, "coverLanes")
        if (!Check.that(shownAgain.length === 1, "shown again, the lanes are back"))
            return
        nothingMovesOnTheCoverInItsFirstSecond(shownAgain[0])
    }

    function nothingMovesOnTheCoverInItsFirstSecond(lanes) {
        var still = pose(lanes)
        tools.pump(1000)
        Check.that(pose(lanes) === still, "nothing moves on the cover in its first second: " + still + " then " + pose(lanes))
    }

    function checkFolder() {
        var page = push(folderPage, { "uri": base })
        var total = files.length + 2
        if (!waitFor(function () { return page.coverModel.count === total && named(frame, "coverTile").length >= 9 }, "the folder's tiles"))
            return
        Check.that(cover.kind === "grid" && texts(frame, "coverHeader") === "Cover121", "a folder's cover is headed by its name: " + texts(frame, "coverHeader"))
        Check.that(named(frame, "coverLanes").length === 0, "Home's lanes are gone")
        var tiles = named(frame, "coverTile")
        Check.that(tiles.slice(0, 3).map(function (t) { return t.isDir + ":" + t.category }).join(",") === "true:folder,true:folder,false:markdown",
               "tiles follow the folder's order, folders first: "
               + tiles.slice(0, 3).map(function (t) { return t.isDir + ":" + t.category }).join(","))
        var note = tiles[2]
        if (waitFor(function () { return named(note, "textPreview").length === 1 }, "a text file's first lines on its tile")) {
            Check.that(named(note, "textPreview")[0].text.indexOf("# Title") === 0,
                   "the tile shows the file's start: " + JSON.stringify(named(note, "textPreview")[0].text.slice(0, 40)))
            Check.that(named(note, "textPreview")[0].font.family !== App.monoFont, "prose in the text font")
            Check.that(named(note, "fileGlyph").length === 0, "no glyph under the text")
            Check.that(note.textAsked === "", "the folder's own text, not read a second time: " + note.textAsked)
            Check.that(named(note, "typeIcon").length === 1 && named(note, "typeIcon")[0].icon === note.typeIcon && note.typeIcon !== "",
                   "its type icon in the corner: " + note.typeIcon)
        }
        Check.that(named(tiles[0], "textPreview").length === 0 && named(tiles[0], "fileGlyph").length === 1, "a folder keeps its glyph")
        Check.that(named(frame, "fileGlyph").length + named(frame, "textPreview").length >= 9,
               "a folder's tiles draw file glyphs or text")
        var wide = Math.floor((frame.width - 2 * Theme.paddingSmall) / 3)
        Check.that(Math.round(tiles[0].mapToItem(frame, 0, 0).x) === 0 && tiles[0].width === wide
               && Math.round(tiles[2].mapToItem(frame, 0, 0).x + tiles[2].width) >= Math.round(frame.width) - 2,
               "a folder's tiles run from edge to edge: " + tiles[0].width + ", not " + wide)
        Check.that(named(frame, "fileGlyph").every(function (g) { return !g.highlighted }),
               "folders in the same plain colour as files")
        var header = named(frame, "coverHeader")[0]
        Check.that(Math.round(header.x) === Math.round(Theme.paddingLarge) && Math.round(header.y) === Math.round(Theme.paddingLarge)
               && Math.round(header.x + header.width) === Math.round(frame.width - Theme.paddingLarge),
               "header keeps a large padding from top and both sides: " + header.x + ", " + header.y + ", " + header.width)
        Check.that(Math.round(tiles[0].mapToItem(frame, 0, 0).y) === Math.round(header.mapToItem(frame, 0, header.height).y + Theme.paddingLarge),
               "tiles start as far under the header as it is from the top")
        Check.that(named(frame, "coverEmpty").length === 0, "no empty text beside tiles")
        frame.width = header.implicitWidth + 4 * Theme.paddingLarge
        Check.that(header.implicitWidth < header.width && header.horizontalAlignment === Text.AlignRight, "a name that fits stands at the right")
        frame.width = Theme.paddingMedium * 4
        Check.that(header.implicitWidth > header.width && header.horizontalAlignment === Text.AlignLeft, "a long one is cut at its end, not its start")
        frame.width = 10 * Theme.paddingLarge

        var empty = push(folderPage, { "uri": base + "Empty/" })
        if (!waitFor(function () { return empty.coverModel.loading === false && texts(frame, "coverHeader") === "Empty" }, "the empty folder"))
            return
        Check.that(named(frame, "coverTile").length === 0 && texts(frame, "coverEmpty") === "lautta-dir-empty",
               "an empty folder says so: " + texts(frame, "coverEmpty"))
        var text = named(frame, "coverEmpty")[0]
        Check.that(Math.abs(text.mapToItem(frame, text.width / 2, text.height / 2).y - (frame.height - cover.actionRoom) / 2) <= 1,
               "in the middle of the cover above its actions")

        var slow = push(slowPage, {})
        Check.that(texts(frame, "coverHeader") === "Slow" && named(frame, "coverEmpty").length === 0, "a folder still loading is not called empty")
        slow.coverModel.loading = false
        Check.that(texts(frame, "coverEmpty") === "lautta-dir-empty", "once loaded it is")
        popTo(3)

        push(plainPage, {})
        Check.that(cover.kind === "grid" && texts(frame, "coverHeader") === "Empty",
               "a page that tells no cover leaves the one of the page below: " + cover.kind + " " + texts(frame, "coverHeader"))
        popTo(2)
        Check.that(texts(frame, "coverHeader") === "Cover121", "back in the folder its cover is back: " + texts(frame, "coverHeader"))
    }

    function checkFile() {
        var viewers = [[markdownViewer, "a.md", "markdown"], [textViewer, "b.md", "markdown"], [imageViewer, "photo.jpg", "image"],
                       [pdfViewer, "c.md", "markdown"], [mediaPlayer, "d.md", "markdown"]]
        for (var i = 0; i < viewers.length; ++i) {
            push(viewers[i][0], { "uri": base + viewers[i][1] })
            var picture = named(frame, "coverPicture")
            Check.that(cover.kind === "file" && texts(frame, "coverHeader") === viewers[i][1] && picture.length === 1
                   && picture[0].category === viewers[i][2],
                   "viewer " + i + " shows its file: " + cover.kind + " " + texts(frame, "coverHeader"))
            popTo(2)
        }
        push(imageViewer, { "uri": base + "photo.jpg" })
        var file = Find.all(frame, function (x) { return x.pictured !== undefined && x.tile !== undefined })[0]
        var picture = named(frame, "coverPicture")[0]
        var header = named(frame, "coverHeader")[0]
        Check.that(picture.width === frame.width && picture.height === frame.height, "the file fills the cover")
        Check.that(picture.thumbnailSource.indexOf("file://") === 0 && picture.thumbnailSource.indexOf("photo.jpg") > 0,
               "a photo's cover asks for its picture: " + picture.thumbnailSource)
        Check.that(named(frame, "coverTile").length === 0, "no tiles behind it")
        Check.that(!file.pictured && named(frame, "coverFade").length === 0 && Qt.colorEqual(header.color, Theme.highlightColor)
               && picture.opacity < 1,
               "without a picture: a dimmed glyph, no fade, name in highlight colour")
        file.pictured = true
        var fade = named(frame, "coverFade")
        Check.that(fade.length === 1 && fade[0].width === frame.width
               && fade[0].height > header.mapToItem(frame, 0, header.height).y
               && Qt.colorEqual(header.color, Theme.lightPrimaryColor) && picture.opacity === 1,
               "on a picture: name in light colour on a dark fade that reaches below it")
        popTo(2)
    }

    function checkLists() {
        push(trashPage, {})
        Check.that(cover.kind === "grid" && texts(frame, "coverHeader") === "lautta-trash-title" && named(frame, "coverTile").length === 0
               && texts(frame, "coverEmpty") === "lautta-dir-empty",
               "an empty Trash has its title and says No files: " + texts(frame, "coverHeader") + " " + texts(frame, "coverEmpty"))
        popTo(2)
        push(recentsPage, { "listModel": recentRows })
        var tiles = named(frame, "coverTile")
        Check.that(texts(frame, "coverHeader") === "lautta-recents-title" && tiles.length === 2
               && tiles.map(function (t) { return t.category }).join(",") === "markdown,image",
               "Recents has its title and a tile per file, by type: " + texts(frame, "coverHeader") + " "
               + tiles.map(function (t) { return t.category }).join(","))
        Check.that(named(frame, "coverEmpty").length === 0, "no empty text beside them")
        if (waitFor(function () { return named(tiles[0], "textPreview").length === 1 }, "a recent text file's first lines on its tile")) {
            Check.that(named(tiles[0], "textPreview")[0].text.indexOf("# Title") === 0 && named(tiles[0], "textPreview")[0].font.family !== App.monoFont,
                   "the recent's tile shows the file's start in the text font: " + JSON.stringify(named(tiles[0], "textPreview")[0].text.slice(0, 40)))
            Check.that(named(tiles[0], "typeIcon").length === 1 && tiles[0].typeIcon !== "", "with its type icon: " + tiles[0].typeIcon)
        }
        Check.that(named(tiles[1], "textPreview").length === 0 && tiles[1].textAsked === "" && tiles[0].textAsked === recentRows.get(0).uri,
               "a photo's tile carries no text and asks for none: " + tiles[1].textAsked)
        Check.that(tiles[0].thumbnailSource === "" && tiles[1].thumbnailSource.indexOf("file://") === 0
               && tiles[1].thumbnailSource.indexOf("photo.jpg") > 0,
               "a recent photo's tile asks for its picture: " + tiles[1].thumbnailSource)
        popTo(1)
        Check.that(cover.kind === "home" && named(frame, "coverLanes").length === 1 && named(frame, "coverHeader").length === 0,
               "back on Home its cover is back")
    }

    function lineText(root) {
        return named(root, "coverLine").map(function (l) { return l.name }).join(",")
    }

    function checkListView() {
        App.setSetting("view_mode", JSON.stringify("list"))
        var page = push(folderPage, { "uri": base })
        var total = files.length + 2
        if (!waitFor(function () { return page.coverModel.count === total && named(frame, "coverLine").length >= 4 }, "the folder's lines"))
            return
        Check.that(cover.kind === "list" && texts(frame, "coverHeader") === "Cover121",
               "a folder in list view has a list cover under its name: " + cover.kind + " " + texts(frame, "coverHeader"))
        Check.that(named(frame, "coverTile").length === 0 && named(frame, "coverGrid")[0].count === 0, "no tiles beside the lines")
        var lines = named(frame, "coverLine")
        Check.that(lineText(frame).indexOf("Empty,Other,a.md,b.md") === 0, "lines follow the folder's order, folders first: " + lineText(frame))
        var icons = lines.map(function (l) { return named(l, "coverLineIcon")[0] })
        Check.that(icons[0].isDir && icons[0].category === "folder" && !icons[2].isDir && icons[2].category === "markdown",
               "each line has its item's glyph: " + icons[0].category + " " + icons[2].category)
        Check.that(icons.every(function (i) { return i.width === Theme.iconSizeSmall && i.glyphSize === Theme.iconSizeSmall
                                                 && i.previewText === "" && Math.round(i.mapToItem(frame, 0, 0).x) === Math.round(Theme.paddingLarge) }),
               "small glyphs, no text previews, on the header's margin: " + icons[0].width + " " + at(icons[0]))
        var label = Find.all(lines[2], function (x) { return x.text === "a.md" && x.truncationMode !== undefined })[0]
        Check.that(label.font.pixelSize === Theme.fontSizeExtraSmall && label.truncationMode === TruncationMode.None
               && Math.round(label.mapToItem(frame, label.width, 0).x) === Math.round(frame.width)
               && Math.round(label.mapToItem(frame, 0, 0).x) === Math.round(Theme.paddingLarge + Theme.iconSizeSmall + Theme.paddingMedium),
               "a name beside its glyph runs to the cover's edge, not cut short: " + at(label) + " " + label.width)
        var edge = named(frame, "coverEdgeFade")
        if (Check.that(edge.length === 1, "one fade along the right edge")) {
            var fadeStart = edge[0].offset * frame.width
            Check.that(edge[0].direction === OpacityRamp.LeftToRight && edge[0].sourceItem.count === named(frame, "coverList")[0].count
                   && Math.abs(fadeStart - (frame.width - 2 * Theme.paddingLarge)) < 0.5
                   && Math.abs(fadeStart + frame.width / edge[0].slope - frame.width) < 0.5,
                   "anything within two large paddings of the right edge fades, gone at the edge, short names too: "
                   + fadeStart + " " + edge[0].slope)
        }
        Check.that(lines[1].height === Theme.iconSizeSmall + Theme.paddingMedium
               && Math.round(lines[1].mapToItem(frame, 0, 0).y - lines[0].mapToItem(frame, 0, 0).y) === Math.round(lines[0].height),
               "lines stack without gaps: " + lines[0].height)
        var header = named(frame, "coverHeader")[0]
        Check.that(Math.round(lines[0].mapToItem(frame, 0, 0).y) === Math.round(header.mapToItem(frame, 0, header.height).y + Theme.paddingLarge),
               "lines start where tiles would")
        var list = named(frame, "coverList")[0]
        Check.that(list.clip && Math.round(list.mapToItem(frame, 0, list.height).y) === Math.round(frame.height - cover.actionRoom),
               "and stay inside the cover, above its actions: " + list.height)
        var ramp = Find.all(list, function (x) { return x.sourceItem !== undefined && x.direction === OpacityRamp.TopToBottom })
        Check.that(ramp.length === 1 && ramp[0].offset === 0.75 && ramp[0].slope === 4
               && named(ramp[0].sourceItem, "coverEdgeFade").length === 1,
               "the lines, edge fade included, fade out at the bottom as tiles do: " + ramp.length)

        App.setSetting("view_mode", JSON.stringify("grid"))
        if (waitFor(function () { return cover.kind === "grid" }, "the grid cover"))
            Check.that(named(frame, "coverLine").length === 0 && named(frame, "coverList")[0].count === 0 && named(frame, "coverTile").length >= 9,
                   "switched to grid, the cover shows tiles and builds no lines")
        App.setSetting("view_mode", JSON.stringify("list"))
        if (waitFor(function () { return cover.kind === "list" }, "the list cover"))
            Check.that(named(frame, "coverLine").length >= 4 && named(frame, "coverTile").length === 0, "and back to lines")
        page.coverModel.setViewPrefs(JSON.stringify({ "viewMode": "grid" }))
        if (waitFor(function () { return cover.kind === "grid" }, "the folder's own grid"))
            Check.that(named(frame, "coverTile").length >= 9, "a folder set to grid keeps tiles though the app shows lists")
        page.coverModel.setViewPrefs(JSON.stringify({ "viewMode": "list" }))
        waitFor(function () { return cover.kind === "list" }, "the folder back in list view")

        var empty = push(folderPage, { "uri": base + "Empty/" })
        if (waitFor(function () { return empty.coverModel.loading === false && texts(frame, "coverHeader") === "Empty" }, "the empty folder"))
            Check.that(cover.kind === "list" && named(frame, "coverLine").length === 0 && texts(frame, "coverEmpty") === "lautta-dir-empty",
                   "an empty folder in list view says so: " + texts(frame, "coverEmpty"))
        popTo(1)

        push(recentsPage, { "listModel": recentRows })
        Check.that(cover.kind === "list" && texts(frame, "coverHeader") === "lautta-recents-title" && lineText(frame) === "a.md,photo.jpg",
               "Recents in list view: a line per file: " + cover.kind + " " + lineText(frame))
        var recent = named(frame, "coverLineIcon")
        Check.that(recent.length === 2 && recent[0].category === "markdown" && recent[1].thumbnailSource.indexOf("photo.jpg") > 0,
               "by type, with the photo's picture")
        Check.that(named(frame, "coverEmpty").length === 0, "no empty text beside them")
        popTo(1)
        push(trashPage, {})
        Check.that(cover.kind === "list" && texts(frame, "coverHeader") === "lautta-trash-title" && named(frame, "coverLine").length === 0
               && texts(frame, "coverEmpty") === "lautta-dir-empty",
               "an empty Trash in list view says No files: " + cover.kind + " " + texts(frame, "coverEmpty"))
        popTo(1)
        push(trashPage, { "listModel": trashRows })
        var trashed = named(frame, "coverLineIcon")
        Check.that(lineText(frame) === "notes.md,Old" && trashed.length === 2 && trashed[0].category === "markdown"
               && trashed[1].isDir && trashed[1].category === "folder",
               "Trash rows tell no type: it comes from the name, folders get the folder glyph: " + lineText(frame) + " "
               + trashed.map(function (i) { return i.category }).join(","))
        popTo(1)
        App.setSetting("view_mode", JSON.stringify("grid"))
    }

    function checkActions() {
        var list = cover.actions
        var room = cover.coverActionArea.height
        Check.that(room > 0 && cover.actionRoom === room, "the actions take the cover's action area: " + cover.actionRoom + " of " + room)
        var homeAction = cover.homeAction
        var searchAction = cover.searchAction
        var homeList = cover.homeActions
        Check.that(pageStack.currentPage === win.home && homeList.enabled && !list.enabled,
               "on Home the cover offers Search alone, no Home: " + homeList.enabled + " " + list.enabled)
        Check.that(String(cover.homeSearchAction.iconSource) === "image://theme/icon-cover-search",
               "its one action is the theme's search icon: " + cover.homeSearchAction.iconSource)
        var light = String(cover.homeIcon(Theme.DarkOnLight))
        var dark = String(cover.homeIcon(Theme.LightOnDark))
        Check.that(light.match(/^file:\/\/\/.*\/qml\/cover\/home-filled-black\.svg$/) !== null && dark.match(/^file:\/\/\/.*\/qml\/cover\/home-filled-white\.svg$/) !== null,
               "the home screen draws the house from a whole file URL as it is: black on a light ambience, white on a dark one: " + light + " " + dark)
        Check.that(String(homeAction.iconSource) === String(cover.homeIcon(Theme.colorScheme))
               && String(searchAction.iconSource) === "image://theme/icon-cover-search",
               "Lautta's house for this ambience, then the theme's search icon: " + homeAction.iconSource + " " + searchAction.iconSource)
        var drawn = [light, dark].map(function (url) {
            var image = Qt.createQmlObject("import QtQuick 2.6; Image { sourceSize.width: 32; sourceSize.height: 32 }", frame)
            image.source = url
            return image
        })
        if (waitFor(function () { return drawn.every(function (i) { return i.status !== Image.Loading }) }, "both houses drawn"))
            Check.that(drawn.every(function (i) { return i.status === Image.Ready && i.paintedWidth === 32 }), "both files draw at icon size")
        drawn.forEach(function (i) { i.destroy() })
        var fade = named(frame, "lanesFade")
        if (Check.that(fade.length === 1, "the lanes fade out")) {
            var gone = (fade[0].offset + 1 / fade[0].slope) * frame.height
            Check.that(fade[0].direction === OpacityRamp.TopToBottom && fade[0].sourceItem === named(frame, "lanesLayers")[0]
                   && Math.abs(gone - (frame.height - room)) < 0.5 && Math.abs(fade[0].offset * frame.height - (frame.height - 2 * room)) < 0.5,
                   "both layers fade over an action row's height, gone where the actions start: " + fade[0].offset + " " + fade[0].slope)
        }

        cover.tasks.activeCount = 1
        Check.that(!list.enabled && !homeList.enabled && cover.actionRoom === 0, "a running task's cover keeps its own two actions")
        cover.tasks.activeCount = 0
        Check.that(homeList.enabled && !list.enabled, "back once it ends")

        push(plainPage, {})
        Check.that(cover.kind === "home" && list.enabled && !homeList.enabled && cover.actionRoom === room,
               "a page over Home shows Home's cover, with Home to go back: " + cover.kind + " " + list.enabled)
        popTo(1)
        Check.that(homeList.enabled && !list.enabled, "back on Home, Search alone again")

        push(folderPage, { "uri": base })
        if (waitFor(function () { return named(frame, "coverTile").length >= 3 }, "the folder's tiles")) {
            var grid = named(frame, "coverGrid")[0]
            Check.that(list.enabled && !homeList.enabled && Math.round(grid.mapToItem(frame, 0, grid.height).y) === Math.round(frame.height - room),
                   "a folder's cover has the actions too, its tiles end above them: " + grid.height)
        }
        push(folderPage, { "uri": base + "Other/" })
        homeAction.triggered()
        if (waitFor(function () { return !pageStack.busy }, "the pages to settle"))
            Check.that(pageStack.currentPage === win.home && pageStack.depth === 1 && homeList.enabled && !list.enabled,
                   "Home goes straight back to Home, where Home leaves the cover: " + pageStack.depth)
        cover.homeSearchAction.triggered()
        if (waitFor(function () { return pageStack.currentPage.objectName === "searchPage" && !pageStack.busy }, "the search page from Home"))
            Check.that(pageStack.currentPage.rootUri === "" && pageStack.depth === 2 && list.enabled && !homeList.enabled,
                   "Search alone on Home's cover opens the search of all locations, then Home is back: " + pageStack.depth)
        popTo(1)

        push(folderPage, { "uri": base })
        searchAction.triggered()
        if (!waitFor(function () { return pageStack.currentPage.objectName === "searchPage" && !pageStack.busy }, "the search page"))
            return
        var search = pageStack.currentPage
        Check.that(search.rootUri === "" && pageStack.depth === 2 && pageStack.previousPage(search) === win.home,
               "Search opens the search of all locations right on top of Home: " + search.rootUri + " " + pageStack.depth)
        searchAction.triggered()
        Check.that(pageStack.currentPage === search && pageStack.depth === 2, "already open, it is kept as it was")

        push(folderPage, { "uri": base })
        var scoped = push(searchPage, { "rootUri": base })
        searchAction.triggered()
        if (waitFor(function () { return pageStack.currentPage !== scoped && pageStack.currentPage.objectName === "searchPage" && !pageStack.busy },
                    "a new search page"))
            Check.that(pageStack.currentPage.rootUri === "" && pageStack.depth === 2,
                   "a folder's search on top is not it: Search opens the one of all locations over Home: " + pageStack.depth)
        homeAction.triggered()
        if (waitFor(function () { return !pageStack.busy }, "the pages to settle"))
            Check.that(pageStack.currentPage === win.home && pageStack.depth === 1, "Home from the search")
    }

    function checkDialogClosing() {
        var below = pageStack.currentPage
        var dialog = pageStack.push(plainDialog)
        if (!waitFor(function () { return pageStack.currentPage === dialog && !pageStack.busy }, "the dialog to open"))
            return
        dialog.accept()
        if (!Check.that(pageStack.busy && pageStack.currentPage === dialog
                    && pageStack.find(function (page) { return page === dialog }) === null,
                    "the closing dialog is still the current page, but out of the stack"))
            return
        var late = lateCover.createObject(frame)
        Check.that(late.source === below && late.kind === "home",
               "a cover made while a dialog closes shows the page below it: " + late.source + " " + late.kind)
        late.destroy()
        waitFor(function () { return pageStack.currentPage === below && !pageStack.busy }, "the dialog to close")
        Check.that(cover.kind === "home", "the cover is Home's once it closed: " + cover.kind)
    }

    function checkTaskCover() {
        var root = tasks.parent
        Check.that(tasks.mode === "idle" && !tasks.active, "no task: idle")
        tasks.activeCount = 3
        tasks.bytesTotal = 1000
        var fill = named(root, "coverFill")
        var progress = named(root, "coverProgress")
        if (!Check.that(tasks.mode === "transferring" && fill.length === 1 && progress.length === 1, "running tasks show fill and percent"))
            return
        Check.that(texts(root, "coverHeader") === "lautta-xfr-cover-count", "header counts the tasks: " + texts(root, "coverHeader"))
        var widths = [100, 500, 900, 2000].map(function (done) {
            tasks.bytesDone = done
            return fill[0].width
        }).join(",")
        Check.that(widths === [0.1, 0.5, 0.9, 1].map(function (f) { return Math.round(root.width * f) }).join(","),
               "the fill grows from the left with the bytes done, never past the cover: " + widths)
        Check.that(fill[0].x === 0 && fill[0].y === 0 && fill[0].height === root.height, "it is as tall as the cover")
        tasks.bytesDone = 500
        Check.that(Find.all(progress[0], function (x) { return x.text === "50%" }).length === 1, "percent is told")
        Check.that(Math.abs(progress[0].y + progress[0].height / 2 - root.height / 2) <= 1, "in the cover's middle")
        Check.that(named(root, "coverRate").length === 0, "no rate while none is known")
        tasks.rate = 2048
        Check.that(texts(root, "coverRate") === "lautta-xfr-rate", "a known rate is told: " + texts(root, "coverRate"))
        Check.that(Math.abs(progress[0].y + progress[0].height / 2 - root.height / 2) <= 1, "both lines stay around the middle")
        var running = String(fill[0].color)
        Check.that(fill[0].color.a > 0 && fill[0].color.a < 0.5, "the fill is see-through: " + fill[0].color.a)

        tasks.pausedCount = 2
        Check.that(tasks.mode === "transferring", "one task running beside paused ones: still running")
        tasks.activeCount = 0
        Check.that(tasks.mode === "paused" && texts(root, "coverHeader") === "lautta-xfr-header-paused",
               "all paused: header says so: " + texts(root, "coverHeader"))
        Check.that(fill[0].visible && String(fill[0].color) !== running && fill[0].color.a > 0 && fill[0].color.a < 0.5
               && fill[0].width === Math.round(root.width / 2),
               "a paused fill keeps its width and loses the highlight colour")

        tasks.pendingCount = 2
        Check.that(tasks.mode === "paused", "tasks wait only once the app closes: " + tasks.mode)
        tasks.closing = true
        Check.that(tasks.mode === "pending" && named(root, "coverFill").length === 0 && named(root, "coverProgress").length === 0
               && texts(root, "coverHeader") === "lautta-app-name",
               "tasks waiting at close: no fill, no percent, header Lautta: " + texts(root, "coverHeader"))
        tasks.closing = false
        tasks.pausedCount = 0
        tasks.pendingCount = 0
        Check.that(!tasks.active, "all done: idle again")
    }

    function checkTasksWin() {
        cover.tasks.activeCount = 1
        Check.that(cover.kind === "tasks" && named(frame, "coverGrid").length === 0 && named(frame, "coverLanes").length === 0,
               "a running task takes the cover: " + cover.kind)
        Check.that(texts(frame, "coverHeader") === "lautta-xfr-cover-count", "one header only, the tasks': " + texts(frame, "coverHeader"))
        cover.tasks.activeCount = 0
        Check.that(cover.kind === "home" && named(frame, "coverLanes").length === 1, "the page's cover is back once it ends")
    }

    Timer {
        interval: 1
        running: !win.scenarioStarted && win.home !== undefined && win.home.status === PageStatus.Active && !pageStack.busy
        onTriggered: {
            win.scenarioStarted = true
            if (!win.makeFolder()) {
                win.scenarioRunning = false
                return
            }
            App.setSetting("view_mode", JSON.stringify("grid"))
            win.checkAsleep()
            cover.live = true
            win.checkHome()
            win.checkTasksWin()
            win.checkFolder()
            win.checkFile()
            win.checkLists()
            win.checkListView()
            win.checkActions()
            win.checkDialogClosing()
            win.checkTaskCover()
            win.reachedEnd = true
            win.scenarioRunning = false
        }
    }
}
