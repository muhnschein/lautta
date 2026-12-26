// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import Nemo.Thumbnailer 1.0
import "../../qml/components"
import "../../qml/components/directory"
import "../../qml/components/FileIcons.js" as FileIcons
import "wait.js" as Wait

ApplicationWindow {
    id: window
    property bool reachedEnd

    readonly property string base: "lautta://user-documents/PdfThumbnails/"
    property string archiveRoot

    ViewerTools { id: tools }

    Component { id: twinIcon; FileIcon {} }

    DirectoryModel {
        id: documents
        uri: "lautta://user-documents/"
    }

    Connections {
        target: Transfers
        onLanded: {
            var zip = JSON.parse(urisJson)[0]
            if (/\.zip$/.test(zip))
                Operations.openArchive(zip, "")
        }
    }

    Connections {
        target: Operations
        onArchiveOpened: window.archiveRoot = rootUri
    }

    function expect(ok, what) {
        if (!ok)
            console.error(what)
        return ok
    }

    function findAll(item, pred, out) {
        if (!item || out.indexOf(item) >= 0)
            return out
        if (pred(item))
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            findAll(kids[i], pred, out)
        if (item.contentItem && item.contentItem !== item)
            findAll(item.contentItem, pred, out)
        return out
    }

    function layOut(view) {
        var flicks = findAll(view, function (x) { return x.forceLayout !== undefined && x.cacheBuffer !== undefined }, [])
        for (var i = 0; i < flicks.length; ++i)
            flicks[i].forceLayout()
    }

    function iconOf(view, category, name) {
        layOut(view)
        var icons = findAll(view, function (x) { return x.thumbnailFailed !== undefined && x.category === category }, [])
        var own = icons.filter(function (x) { return x.thumbnailSource.indexOf("/" + name) > 0 })
        return own.length === 1 ? own[0] : null
    }

    function systemThumbnailOf(icon) {
        return findAll(icon, function (x) { return x.priority !== undefined && x.mimeType !== undefined }, [])[0]
    }

    function until(done) {
        Wait.until(tools.pump, done)
        return done()
    }

    function push(uri) {
        pageStack.push(pageComponent, { "folderUri": uri }, PageStackAction.Immediate)
        expect(until(function () { var v = pageStack.currentPage.view; return v && !v.model.loading && v.model.count > 0 }),
               "the folder lists " + uri)
        return pageStack.currentPage.view
    }

    function checkLocal(view) {
        until(function () { return iconOf(view, "pdf", "readable.pdf") && iconOf(view, "pdf", "secret.pdf") })
        var names = ["readable.pdf", "secret.pdf"]
        for (var i = 0; i < names.length; ++i) {
            var icon = iconOf(view, "pdf", names[i])
            if (!expect(icon, names[i] + " asks for a thumbnail"))
                continue
            expect(icon.thumbnailSource.indexOf("file://") === 0, "of the file itself: " + icon.thumbnailSource)
            var system = systemThumbnailOf(icon)
            if (!expect(system, names[i] + " asks the system thumbnailer"))
                continue
            expect(String(system.source) === icon.thumbnailSource && system.mimeType === "application/pdf",
                   "for that file, with the PDF type: " + system.source + " " + system.mimeType)
            expect(system.fillMode === Thumbnail.PreserveAspectFit, "the whole page, not Nemo's middle crop")
            var asked = FileIcons.request(icon.thumbnailSource, icon.height, 2 * icon.height)
            expect(system.sourceSize.width === icon.height && system.sourceSize.height === asked.height && asked.height <= 2.5 * icon.height,
                   "as wide as the icon, about twice as tall: " + system.sourceSize + ", icon " + icon.width)
            checkPageFrame(icon, system)
        }
    }

    function checkPhoto(view) {
        until(function () { return iconOf(view, "image", "photo.jpg") })
        var icon = iconOf(view, "image", "photo.jpg")
        var system = icon ? systemThumbnailOf(icon) : null
        if (expect(system, "a photo asks the system thumbnailer"))
            expect(system.fillMode === Thumbnail.PreserveAspectCrop && system.sourceSize.width === system.sourceSize.height && system.sourceSize.height === icon.height
                   && Math.abs(system.height - icon.height) < 1 && system.y === 0 && !system.parent.clip,
                   "a photo stays cropped to the tile: " + system.sourceSize + " " + system.height)
    }

    function photoIcon(side, stamp, width) {
        return twinIcon.createObject(window.contentItem, { "width": width || side, "height": side, "size": side, "category": "image",
                                                           "mimeType": "image/jpeg", "thumbnailSource": "file:///a.jpg" + stamp })
    }

    function checkSharedPhoto() {
        var row = photoIcon(58, "#1000.5.")
        var tile = photoIcon(152, "#1000.5.")
        var edited = photoIcon(152, "#1000.5.")
        edited.thumbnailSource = "file:///a.jpg#1007.5."
        var asked = [row, tile, edited].map(function (icon) { return systemThumbnailOf(icon).sourceSize })
        var keys = asked.map(function (size) { return size.width ^ size.height })
        expect(keys[0] !== keys[1] && keys[1] !== keys[2] && keys[0] !== keys[2],
               "a list icon, a tile and an edited photo's tile get their own pictures: " + asked)
        var clips = [row, tile, edited].map(function (icon) { return systemThumbnailOf(icon).parent.clip })
        expect(JSON.stringify(clips) === JSON.stringify(asked.map(function (size) { return size.width !== size.height })),
               "a picture that isn't square is cut to its tile, a square one needs no cutting: " + clips + " for " + asked)
        expect(clips[0] === false && clips[1] === true, "the first is square, the second is not: " + clips)
        var again = photoIcon(152, "#1000.5.")
        expect(String(systemThumbnailOf(again).sourceSize) === String(asked[1]),
               "the same tile again asks for the same picture")
        var narrow = photoIcon(152, "#1000.5.", 151)
        var system = systemThumbnailOf(narrow)
        expect(String(system.sourceSize) === String(asked[1]) && system.parent.clip,
               "a tile in a column one pixel narrower shows the same picture, cut: " + system.sourceSize)
        var uneven = photoIcon(107.5, "#1000.5.")
        var cover = photoIcon(384, "#1000.5.", 240)
        var shown = [row, tile, edited, narrow, uneven, cover]
        expect(systemThumbnailOf(cover).height > 384, "the cover's photo is taller than the cover")
        shown.forEach(function (icon) {
            var drawn = systemThumbnailOf(icon)
            expect(drawn.width === drawn.sourceSize.width && drawn.height === drawn.sourceSize.height,
                   "a photo is drawn at the size asked for, never scaled: " + drawn.width + "x" + drawn.height + " for " + drawn.sourceSize)
            expect(drawn.x === 0 && drawn.y === 0 && drawn.width >= icon.width && drawn.height >= icon.height,
                   "and covers its tile: " + drawn.width + "x" + drawn.height + " on " + icon.width + "x" + icon.height)
            expect(drawn.height === Math.ceil(icon.height) || drawn.height > Math.ceil(icon.height) && drawn.parent.clip,
                   "what is taller than the tile is cut: " + drawn.height + " on " + icon.height)
        })
        var first = photoIcon(152, "", 151)
        first.thumbnailSource = "file:///b.jpg"
        expect(systemThumbnailOf(first).sourceSize.height === 152 && systemThumbnailOf(first).parent.clip,
               "so does a file's first picture: " + systemThumbnailOf(first).sourceSize)
        var icons = [row, tile, edited, again, narrow, uneven, cover, first]
        icons.forEach(function (icon) { icon.destroy() })
    }

    function checkServerPhoto() {
        var icon = photoIcon(152, "")
        icon.thumbnailSource = "image://lautta-thumb/lautta://nowhere/a.jpg"
        var image = findAll(icon, function (x) { return x.horizontalAlignment !== undefined && x.sourceSize !== undefined }, [])[0]
        if (!expect(image, "a photo from a server is drawn by the app"))
            return
        var asked = []
        var note = function () { asked.push(image.source + " " + image.sourceSize) }
        image.sourceChanged.connect(note)
        image.sourceSizeChanged.connect(note)
        expect(!image.parent.clip && image.width === 152 && image.height === 152, "it fills its tile")
        expect(image.fillMode === Image.PreserveAspectCrop && image.horizontalAlignment === Image.AlignHCenter
               && image.verticalAlignment === Image.AlignVCenter, "with the middle of the photo")
        icon.width = 151
        expect(image.sourceSize.width === 152 && image.sourceSize.height === 152 && asked.length === 0,
               "in a column one pixel narrower it keeps its picture: " + image.sourceSize + " " + asked)
        expect(image.width === 152 && image.x === 0 && image.parent.width === 151 && image.parent.clip,
               "drawn as before and cut by that pixel: " + image.width + " in " + image.parent.width)
        icon.destroy()
    }

    function serverPictureSize(side, category) {
        var icon = photoIcon(side, "")
        icon.category = category
        icon.thumbnailSource = "image://lautta-thumb/lautta://nowhere/a"
        var image = findAll(icon, function (x) { return x.horizontalAlignment !== undefined && x.sourceSize !== undefined }, [])[0]
        var size = image ? Number(String(image.source).split("?size=")[1]) : -1
        icon.destroy()
        return size
    }

    function checkServerPictureSizes() {
        var asked = [serverPictureSize(152, "image"), serverPictureSize(235, "image"),
                     serverPictureSize(Theme.iconSizeMedium, "image"), serverPictureSize(152, "pdf")]
        expect(asked[0] === 203 && asked[1] === 314, "a 4:3 photo's shorter side fills a tile: " + asked)
        expect(asked[2] === Math.ceil(Theme.iconSizeMedium), "a list icon asks for its own size: " + asked)
        expect(asked[3] === 152, "and so does a PDF, drawn as wide as asked: " + asked)
    }

    function standInOf(icon) {
        return findAll(icon, function (x) { return x.objectName === "standIn" }, [])[0]
    }

    function checkStandIn() {
        var icon = photoIcon(152, "")
        icon.thumbnailSource = "image://lautta-thumb/lautta://nowhere/a.jpg"
        var standIn = standInOf(icon)
        var image = standIn.parent.children[0]
        expect(String(standIn.source) === "" && !icon.thumbnailReady, "a photo first waits for its own picture: " + standIn.source)
        expect(until(function () { return String(standIn.source) === image.source + "&cached=1" }),
               "then asks for one kept earlier: " + standIn.source)
        standIn.source = Qt.resolvedUrl("host/fixtures/photo.jpg")
        expect(until(function () { return icon.thumbnailReady }), "which counts as its picture")
        expect(standIn.visible && !image.visible && standIn.width === 152 && standIn.height === 152
               && standIn.fillMode === Image.PreserveAspectCrop, "and fills the tile: " + standIn.width + "x" + standIn.height)
        image.source = Qt.resolvedUrl("host/fixtures/photo.jpg") + "#new"
        expect(until(function () { return image.status === Image.Ready }), "its own picture comes")
        expect(image.visible && !standIn.visible && icon.thumbnailReady && !standIn.parent.late, "and takes over")
        icon.destroy()
        var others = [["pdf", "application/pdf"], ["audio", "audio/mpeg"], ["image", "image/svg+xml"]]
        others.forEach(function (kind) {
            var other = photoIcon(152, "")
            other.category = kind[0]
            other.mimeType = kind[1]
            other.thumbnailSource = "image://lautta-thumb/lautta://nowhere/a"
            expect(!standInOf(other).parent.waiting, "only photos ask for an earlier picture, not " + kind[1])
            other.destroy()
        })
    }

    function near(a, b) {
        return Math.abs(a - b) < 1
    }

    function framed(system, x, y, width, height) {
        return system.x === x && system.y === y && near(system.width, width) && near(system.height, height)
                && system.width === Math.round(system.width) && system.height === Math.round(system.height)
    }

    function checkPageFrame(icon, system) {
        var w = Math.round(icon.width)
        var frame = system.parent
        system.implicitWidth = 1000
        system.implicitHeight = 1414
        expect(system.width === w && system.height === Math.ceil(1.414 * w),
               "a scaled page ends on a whole pixel, never short: " + system.width + "x" + system.height)
        system.implicitWidth = w
        system.implicitHeight = Math.round(w * 842 / 595)
        expect(frame.clip && near(frame.width, icon.width) && near(frame.height, icon.height),
               "the tile cuts the page: " + frame.width + "x" + frame.height)
        expect(framed(system, 0, 0, w, system.implicitHeight),
               "a portrait page shows from its top, unscaled: " + system.x + "," + system.y + " " + system.width + "x" + system.height)
        system.implicitHeight = Math.round(w / 2)
        expect(framed(system, 0, 0, 2 * w, w),
               "a landscape page shows from its left, as tall as the tile: " + system.x + "," + system.y + " " + system.width + "x" + system.height)
        system.implicitWidth = Math.round(w / 2)
        system.implicitHeight = 2 * w
        expect(framed(system, 0, 0, w, 4 * w),
               "a page over twice as tall as wide shows from its top, as wide as the tile: " + system.x + "," + system.y + " " + system.width + "x" + system.height)
        system.implicitWidth = 0
        system.implicitHeight = 0
        expect(framed(system, 0, 0, w, 4 * w),
               "a page told no size keeps the size seen: " + system.width + "x" + system.height)
        var twin = twinIcon.createObject(window.contentItem, { "width": icon.width, "height": icon.height, "size": icon.size,
                                                               "category": "pdf", "mimeType": "application/pdf",
                                                               "thumbnailSource": icon.thumbnailSource })
        var joined = systemThumbnailOf(twin)
        expect(joined && joined !== system, "a second icon of the file asks the system thumbnailer too")
        if (joined && joined !== system) {
            expect(joined.implicitWidth === 0 && framed(joined, 0, 0, w, 4 * w),
                   "and shows the page at the size the first saw: " + joined.width + "x" + joined.height)
            twin.width = icon.width + 3
            twin.height = icon.height + 3
            joined.implicitWidth = 1
            expect(joined.width === 0 && joined.height === 0,
                   "resized, it drops the size seen at the old size: " + joined.width + "x" + joined.height)
        }
        twin.destroy()
        var other = twinIcon.createObject(window.contentItem, { "width": icon.width + 10, "height": icon.height + 10, "size": icon.size + 10,
                                                                "category": "pdf", "mimeType": "application/pdf",
                                                                "thumbnailSource": icon.thumbnailSource })
        var fresh = systemThumbnailOf(other)
        if (expect(fresh, "an icon of another size asks the system thumbnailer"))
            expect(fresh.width === 0 && fresh.height === 0, "and takes no size from the first: " + fresh.width + "x" + fresh.height)
        other.destroy()
    }

    function checkArchive() {
        Operations.compress(JSON.stringify([base + "readable.pdf", base + "secret.pdf"]), "lautta://user-documents/",
                            "pdf-thumbnails", "zip", "")
        if (!expect(until(function () { return window.archiveRoot.length > 0 }), "the archive opens"))
            return
        var view = push(window.archiveRoot)
        until(function () { return iconOf(view, "pdf", "readable.pdf") && iconOf(view, "pdf", "secret.pdf") })
        var good = iconOf(view, "pdf", "readable.pdf")
        var locked = iconOf(view, "pdf", "secret.pdf")
        if (expect(good && locked, "both PDFs of the archive ask for a thumbnail of the app")) {
            expect(good.thumbnailSource.indexOf("image://lautta-thumb/") === 0, "from the thumbnail provider: " + good.thumbnailSource)
            expect(until(function () { return good.thumbnailReady }), "the first page of a readable PDF shows")
            expect(until(function () { return locked.thumbnailFailed }), "an encrypted PDF has no thumbnail")
        }
        pageStack.pop(null, PageStackAction.Immediate)
    }

    Component.onCompleted: {
        documents.createFolder("PdfThumbnails")
        expect(until(function () { return documents.indexOf(base.replace(/\/$/, "")) >= 0 }), "the folder is made")
        expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/two-pages.pdf"), base + "readable.pdf")
               && tools.installFixture(Qt.resolvedUrl("host/fixtures/secret.pdf"), base + "secret.pdf")
               && tools.installFixture(Qt.resolvedUrl("host/fixtures/photo.jpg"), base + "photo.jpg"), "fixtures installed")
        App.setSetting("view_mode", JSON.stringify("grid"))
        App.setSetting("thumbnails_remote", JSON.stringify(true))
        var view = push(base)
        expect(view.gridMode, "a grid")

        checkLocal(view)
        checkPhoto(view)
        checkSharedPhoto()
        checkServerPhoto()
        checkServerPictureSizes()
        checkStandIn()
        App.setSetting("view_mode", JSON.stringify("list"))
        expect(until(function () { return !view.gridMode }), "a list")
        checkLocal(view)
        App.setSetting("view_mode", JSON.stringify("grid"))
        expect(until(function () { return view.gridMode }), "the grid again")
        checkArchive()

        App.setSetting("thumbnails_local", JSON.stringify(false))
        expect(until(function () { return findAll(view, function (x) { return x.thumbnailFailed !== undefined && x.category === "pdf" && x.thumbnailSource.length > 0 }, []).length === 0 }),
               "without thumbnails no PDF asks for one")

        App.setSetting("thumbnails_local", JSON.stringify(true))
        App.setSetting("view_mode", JSON.stringify("list"))
        reachedEnd = true
    }

    Component {
        id: pageComponent

        Page {
            id: page

            property string folderUri
            property alias view: folder

            DirectoryView {
                id: folder

                anchors.fill: parent
                uri: page.folderUri
            }
        }
    }
}
