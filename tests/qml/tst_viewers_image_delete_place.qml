// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/viewers"
import "wait.js" as Wait

ApplicationWindow {
    id: window
    property bool reachedEnd
    readonly property string folder: "lautta://user-pictures/DeletePlace/"
    property int removals
    property int landings

    ViewerTools { id: tools }

    DirectoryModel {
        id: pictures
        uri: "lautta://user-pictures/"
    }

    Connections {
        target: Operations
        onRemoved: window.removals++
    }

    Connections {
        target: Transfers
        onFinished: window.landings++
    }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function waitFor(done, what) {
        Wait.until(tools.pump, done)
        return expect(done(), "timed out waiting for " + what)
    }

    function shows(viewer) {
        return App.nameOf(viewer.currentUri) + " at " + viewer.slideshow.currentIndex + " of " + viewer.total
    }

    function open(name, count) {
        var viewer = pageStack.push(viewerComponent, { "uri": folder + name, "folderUri": folder }, PageStackAction.Immediate)
        waitFor(function () { return viewer.total === count && !pageStack.busy }, count + " photos")
        return viewer
    }

    function goTo(viewer, name, index) {
        viewer.slideshow.currentIndex = index
        waitFor(function () { return viewer.currentUri === folder + name }, name + ", shows " + shows(viewer))
    }

    function toTrash(on) {
        App.setSetting("recently_deleted", JSON.stringify(on))
        App.setSetting("remorse_seconds", JSON.stringify(1))
    }

    function removeForGood(viewer) {
        viewer.remove()
        waitFor(function () { return !pageStack.busy && pageStack.currentPage.uris !== undefined }, "the delete dialog")
        pageStack.currentPage.accept()
        waitFor(function () { return !pageStack.busy && pageStack.currentPage === viewer }, "the viewer again")
    }

    function nothingMovesTheViewer(viewer, expected, what) {
        waitFor(function () { return shows(viewer) === expected }, what + ": " + expected + ", shows " + shows(viewer))
        tools.pump(1500)
        expect(shows(viewer) === expected, what + ": still " + expected + " a while later, shows " + shows(viewer))
    }

    function trashingShowsTheNextPhoto() {
        toTrash(true)
        var viewer = open("p0.jpg", 7)
        goTo(viewer, "p3.jpg", 3)
        viewer.remove()
        nothingMovesTheViewer(viewer, "p4.jpg at 3 of 6", "after moving p3 to the Trash")
        goTo(viewer, "p1.jpg", 1)
        viewer.remove()
        nothingMovesTheViewer(viewer, "p2.jpg at 1 of 5", "after moving p1 to the Trash")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function deletingForGoodShowsTheNextPhoto() {
        toTrash(false)
        var viewer = open("p6.jpg", 5)
        goTo(viewer, "p4.jpg", 2)
        var landed = landings
        removeForGood(viewer)
        waitFor(function () { return landings > landed }, "the delete to finish")
        nothingMovesTheViewer(viewer, "p5.jpg at 2 of 4", "after deleting p4")
        goTo(viewer, "p6.jpg", 3)
        removeForGood(viewer)
        nothingMovesTheViewer(viewer, "p5.jpg at 2 of 3", "after deleting the last photo")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function aPhotoDeletedWhileTheViewSlidesToItLeavesTheScreen() {
        expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/photo.jpg"), folder + "p3.jpg"), "p3 again")
        var viewer = open("p2.jpg", 4)
        viewer.slideshow.moveDuration = 4000
        goTo(viewer, "p3.jpg", 2)
        expect(viewer.slideshow.moving, "the view slides to p3")
        Operations.remove(JSON.stringify([folder + "p3.jpg"]))
        nothingMovesTheViewer(viewer, "p5.jpg at 2 of 3", "after p3 went away mid-slide")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function aPhotoGoneElsewhereKeepsTheOneShown() {
        var viewer = open("p0.jpg", 3)
        goTo(viewer, "p2.jpg", 1)
        Operations.remove(JSON.stringify([folder + "p0.jpg"]))
        nothingMovesTheViewer(viewer, "p2.jpg at 0 of 2", "after p0 went away")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function findField(item) {
        if (!item)
            return null
        if (item.errorHighlight !== undefined && item.visible)
            return item
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i) {
            var found = findField(kids[i])
            if (found)
                return found
        }
        return null
    }

    function aRenamedPhotoStaysOnScreen() {
        var viewer = open("p2.jpg", 2)
        goTo(viewer, "p5.jpg", 1)
        viewer.showMore()
        waitFor(function () { return !pageStack.busy && pageStack.currentPage.choose !== undefined }, "the More page")
        pageStack.currentPage.choose("rename")
        waitFor(function () { return !pageStack.busy && pageStack.currentPage.newName !== undefined }, "the rename dialog")
        var dialog = pageStack.currentPage
        findField(dialog).text = "a.jpg"
        waitFor(function () { return dialog.canAccept }, "the new name")
        dialog.accept()
        nothingMovesTheViewer(viewer, "a.jpg at 0 of 2", "after renaming p5 to a")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    Component.onCompleted: {
        pageStack.push(emptyPage, {}, PageStackAction.Immediate)
        waitFor(function () { return !pictures.loading }, "Pictures")
        pictures.createFolder("DeletePlace")
        waitFor(function () { pictures.refresh(); Wait.until(tools.pump, function () { return !pictures.loading }); return pictures.nameKind("DeletePlace") === "folder" }, "the folder")
        for (var i = 0; i < 7; ++i)
            expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/photo.jpg"), folder + "p" + i + ".jpg"), "fixture " + i)
        trashingShowsTheNextPhoto()
        deletingForGoodShowsTheNextPhoto()
        aPhotoDeletedWhileTheViewSlidesToItLeavesTheScreen()
        aPhotoGoneElsewhereKeepsTheOneShown()
        aRenamedPhotoStaysOnScreen()
        App.setSetting("recently_deleted", JSON.stringify(true))
        App.setSetting("remorse_seconds", JSON.stringify(5))
        reachedEnd = true
    }

    Component {
        id: emptyPage
        Page { }
    }

    Component {
        id: viewerComponent
        ImageViewer { }
    }
}
