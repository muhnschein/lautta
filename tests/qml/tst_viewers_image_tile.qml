// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Nemo.Thumbnailer 1.0
import Lautta 1.0
import "../../qml/viewers"
import "../../qml/components/viewers"
import "../../qml/components/viewers/gallery"
import "../../qml/components/viewers/ViewerImage.js" as ViewerImage
import "check.js" as Check

ApplicationWindow {
    id: window

    property bool reachedEnd
    readonly property string folder: "lautta://user-pictures/ViewerTile/"

    ViewerTools { id: tools }
    DirectoryModel {
        id: pictures
        uri: "lautta://user-pictures/"
    }

    Component {
        id: galleryMaker
        GalleryImage { width: 540; height: 960 }
    }

    Component {
        id: viewerMaker
        ImageViewer {}
    }

    function named(item, name) {
        if (!item)
            return null
        if (item.objectName === name)
            return item
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i) {
            var found = named(kids[i], name)
            if (found)
                return found
        }
        return item.contentItem && item.contentItem !== item ? named(item.contentItem, name) : null
    }

    function gallery(name, size) {
        return galleryMaker.createObject(pageStack.currentPage, {
            "placeholder": ViewerImage.placeholder(App, folder + name),
            "tile": ViewerImage.tile(App, folder + name, size),
            "tileSize": size
        })
    }

    function describe(item) {
        return item.x + "," + item.y + " " + item.width + "x" + item.height + " visible " + item.visible
    }

    function checkTileUrl() {
        var local = App.localUrl(folder + "a%20b%23c.jpg")
        Check.that(local.indexOf("/a%20b%23c.jpg") > 0, "local URL percent-encoded: " + local)
        Check.that(ViewerImage.tile(App, folder + "a%20b%23c.jpg", 170)
               === "image://nemoThumbnail/" + local,
               "tile URL percent-encoded: " + ViewerImage.tile(App, folder + "a%20b%23c.jpg", 170))
        Check.that(ViewerImage.tile(App, folder + "a.jpg", 0) === "", "no tile size: no tile")
        Check.that(ViewerImage.tile(App, "lautta://nosuch/a.jpg", 170) === "", "image not on the device: no tile")
    }

    function checkPortrait() {
        var g = gallery("a%20b%23c.jpg", 170)
        var shape = named(g, "placeholderImage")
        var tile = named(g, "tileImage")
        Check.that(tile.status === Image.Loading, "tile loads off the GUI thread: status " + tile.status)
        Check.waitFor(tools.pump, function () { return shape.status === Image.Ready && tile.status === Image.Ready }, "the portrait's tile")
        Check.that(shape.implicitWidth === 32 && shape.implicitHeight === 64,
               "placeholder: the upright shape, " + shape.implicitWidth + "x" + shape.implicitHeight)
        Check.that(tile.sourceSize.width === 170 && tile.sourceSize.height === 170,
               "tile asked at the grid's size: " + tile.sourceSize.width + "x" + tile.sourceSize.height)
        Check.that(tile.visible && tile.x === 30 && tile.y === 240 && tile.width === 480 && tile.height === 480,
               "portrait's tile: its middle, " + describe(tile))
        var fill = named(g, "tileFill")
        Check.that(fill.visible && fill.x === 30 && fill.y === 0 && fill.width === 480 && fill.height === 960,
               "portrait's tile fill: the whole shape, " + describe(fill))
        Check.that(fill.extent.width === 1 && fill.extent.height === 2 && fill.pixels === 480,
               "portrait's tile fill: shape two tiles high, " + fill.extent + " of " + fill.pixels + " px")
        Check.that(fill.source.sourceItem === tile && fill.source.hideSource,
               "tile drawn by its fill only: " + fill.source.sourceItem + " hidden " + fill.source.hideSource)
        Check.that(fill.source.mipmap && fill.source.textureSize.width === 256 && fill.source.textureSize.height === 256,
               "tile fill blurs from mipmaps: " + fill.source.mipmap + " " + fill.source.textureSize)
        g.source = ViewerImage.source(folder + "a%20b%23c.jpg")
        Check.waitFor(tools.pump, function () { return g.photo.status === Image.Ready && g.photo.opacity === 1 }, "the photo")
        Check.that(!tile.visible && !fill.visible && !shape.visible, "photo shown: tile and its fill go, " + describe(fill))
        g.destroy()
    }

    function checkLandscape() {
        var g = gallery("wide.jpg", 340)
        var shape = named(g, "placeholderImage")
        var tile = named(g, "tileImage")
        Check.waitFor(tools.pump, function () { return shape.status === Image.Ready && tile.status === Image.Ready }, "the landscape's tile")
        Check.that(tile.visible && Math.abs(tile.x - 67.5) <= 0.5 && Math.abs(tile.y - 277.5) <= 0.5
               && tile.width === 405 && tile.height === 405,
               "landscape's tile: its middle, " + describe(tile))
        var fill = named(g, "tileFill")
        Check.that(fill.visible && fill.x === 0 && Math.abs(fill.y - 277.5) <= 0.5 && fill.width === 540 && fill.height === 405,
               "landscape's tile fill: the whole shape, " + describe(fill))
        Check.that(Math.abs(fill.extent.width - 4 / 3) < 0.001 && fill.extent.height === 1 && fill.pixels === 405,
               "landscape's tile fill: shape 4/3 tiles wide, " + fill.extent + " of " + fill.pixels + " px")
        g.destroy()
    }

    function checkCameraOver() {
        var g = gallery("cam.jpg", 170)
        var thumb = named(g, "placeholderImage")
        var tile = named(g, "tileImage")
        Check.waitFor(tools.pump, function () { return thumb.status === Image.Ready && tile.status === Image.Ready }, "the camera photo's tile")
        var fill = named(g, "tileFill")
        Check.that(thumb.implicitWidth === 80 && tile.z < thumb.z && fill.z < thumb.z,
               "camera thumbnail over the tile and its fill: z " + tile.z + ", " + fill.z + " under " + thumb.z)
        g.destroy()
    }

    function allTiles(item, out) {
        if (item.objectName === "tileImage" && out.indexOf(item) < 0)
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            allTiles(kids[i], out)
        if (item.contentItem && item.contentItem !== item)
            allTiles(item.contentItem, out)
        return out
    }

    function shownTile(viewer) {
        var slot = viewer.slideshow ? viewer.slideshow.currentItem : null
        return slot && slot.item ? named(slot.item, "tileImage") : null
    }

    function checkViewerHandsSize() {
        var want = String(Qt.resolvedUrl(ViewerImage.tile(App, folder + "a.jpg", 170)))
        var viewer = pageStack.push(viewerMaker, { "uri": folder + "a.jpg", "folderUri": folder, "tileSize": 170 },
                                    PageStackAction.Immediate)
        var tile = shownTile(viewer)
        Check.that(!viewer.inFolder && tile !== null && String(tile.source) === want && tile.sourceSize.width === 170,
               "photo alone: the opener's tile, " + (tile ? tile.source + " at " + tile.sourceSize.width : "none"))
        Check.waitFor(tools.pump, function () { return viewer.inFolder }, "the folder's listing")
        Check.waitFor(tools.pump, function () { tile = shownTile(viewer); return tile !== null && tile.status === Image.Ready }, "the folder view's tile")
        Check.that(String(tile.source) === want && tile.sourceSize.width === 170,
               "folder's view: the opener's tile, " + tile.source + " at " + tile.sourceSize.width)
        var asked = allTiles(viewer.slideshow, []).filter(function (t) { return String(t.source) !== "" })
        Check.that(allTiles(viewer.slideshow, []).length > 1 && asked.length === 1,
               "neighbours ask no tile: " + asked.map(function (t) { return t.source }).join(" "))
        pageStack.pop(undefined, PageStackAction.Immediate)
    }

    Component.onCompleted: {
        pictures.createFolder("ViewerTile")
        Check.waitFor(tools.pump, function () { return pictures.indexOf(folder.slice(0, -1)) >= 0 }, "the folder")
        if (!Check.that(tools.installFixture(Qt.resolvedUrl("host/fixtures/photo.jpg"), folder + "a.jpg")
                    && tools.installFixture(Qt.resolvedUrl("host/fixtures/photo.jpg"), folder + "a%20b%23c.jpg")
                    && tools.installFixture(Qt.resolvedUrl("host/fixtures/large-photo.jpg"), folder + "wide.jpg")
                    && tools.installFixture(Qt.resolvedUrl("host/fixtures/camera.jpg"), folder + "cam.jpg"),
                    "fixtures installed"))
            return
        pageStack.push(pageComponent, {}, PageStackAction.Immediate)
        checkTileUrl()
        checkPortrait()
        checkLandscape()
        checkCameraOver()
        checkViewerHandsSize()
        reachedEnd = true
    }

    Component {
        id: pageComponent
        Page {}
    }
}
