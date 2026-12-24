// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components/viewers"
import "../components/viewers/gallery"
import "../components/ErrorText.js" as ErrorText
import "../components/directory/ContextActions.js" as Actions

FullscreenContentPage {
    id: page

    property string uri
    readonly property string coverKind: "file"
    readonly property string coverUri: currentUri
    property string folderUri: App.parentUri(uri)
    property int tileSize
    property bool video
    property string mimeType

    property bool listed
    readonly property bool inFolder: images.count > 0 && (listed || images.indexOf(uri) >= 0)
    readonly property var slideshow: viewLoader.item
    readonly property string currentUri: slideshow && slideshow.currentItem ? slideshow.currentItem.itemUri : uri
    readonly property int total: inFolder ? images.count : 1
    property string placeUri
    property int placeIndex
    property string renamedTo
    property real deletion: -1

    function sourceFor(imageUri) {
        return slideshow.sourceOf(imageUri)
    }

    function remove() {
        var target = page.currentUri
        var deleteIt = function () {
            Operations.remove(JSON.stringify([target]))
        }
        if (Operations.deletesPermanently(JSON.stringify([target]))) {
            var props = { "uris": [target] }
            var below = pageStack.previousPage(page)
            if (page.total <= 1 && below) {
                props.acceptDestination = below
                props.acceptDestinationAction = PageStackAction.Pop
            }
            var dialog = pageStack.push(Qt.resolvedUrl("../dialogs/DeleteDialog.qml"), props)
            dialog.accepted.connect(deleteIt)
            return
        }
        //% "Moving to trash"
        remorse.execute(qsTrId("lautta-viewers-trashing"), function () {
            deleteIt()
            if (page.total <= 1)
                pageStack.pop()
        }, App.setting("remorse_seconds") * 1000)
    }

    function askRename() {
        var target = page.currentUri
        var dialog = pageStack.replace(Qt.resolvedUrl("../dialogs/RenameDialog.qml"), { "uri": target, "isDir": false })
        dialog.accepted.connect(function () {
            renamer.pendingName = dialog.newName
            renamer.rename(target, dialog.newName)
        })
    }

    function showDetails() {
        pageStack.push(Qt.resolvedUrl("../components/viewers/ImageDetailsPage.qml"),
                       { "uri": page.currentUri, "imageSource": page.sourceFor(page.currentUri) })
    }

    function showMore() {
        var more = pageStack.push(Qt.resolvedUrl("../components/viewers/ImageMorePage.qml"), {
            "uri": page.currentUri, "changeable": App.canChange(page.currentUri),
            "writable": App.canAddTo(App.parentUri(page.currentUri))
        })
        more.renameChosen.connect(page.askRename)
        more.pathCopied.connect(page.sayCopied)
    }

    function sayCopied() {
        notice.text = Actions.copiedText()
        notice.show()
    }

    function say(kind, item) {
        notice.text = ErrorText.message(kind, { "item": item, "location": App.locationName(page.currentUri), "fetched": true })
        notice.show()
    }

    function rememberPlace() {
        placeUri = renamedTo || currentUri
        placeIndex = slideshow.currentIndex
        renamedTo = ""
    }

    function place() {
        if (!inFolder || placeUri === "")
            return
        var at = images.indexOf(placeUri)
        slideshow.currentIndex = at >= 0 ? at : Math.min(placeIndex, images.count - 1)
        placeUri = ""
    }

    allowedOrientations: Orientation.All
    backNavigation: !(slideshow && slideshow.zoomed)

    DirectoryModel {
        id: renamer

        property string pendingName

        onRenamed: {
            page.uri = newUri
            page.renamedTo = newUri
            images.reload()
        }
        onRenameFailed: page.say(kind, pendingName)
    }

    ViewerNotes { id: tools }

    ExternalActions {
        id: external
        uri: page.currentUri
        onFailed: page.say(kind, App.nameOf(uri))
    }

    Connections {
        target: Operations
        onRemoved: {
            page.deletion = transferId
            images.reload()
        }
    }

    Connections {
        target: Transfers
        onFinished: if (id === page.deletion) images.reload()
    }

    onCurrentUriChanged: tools.noteViewed(currentUri)

    Loader {
        id: viewLoader
        anchors.fill: parent
        sourceComponent: page.inFolder ? folderView : imageView
    }

    Component {
        id: imageView
        FlickableImageView {
            objectName: "flickableView"
            model: [{ "uri": page.uri, "video": page.video, "mimeType": page.mimeType }]
            held: remorse.active
            tileUri: page.uri
            tileSize: page.tileSize
        }
    }

    Component {
        id: folderView
        FlickableImageView {
            objectName: "flickableView"
            model: images
            held: remorse.active
            tileUri: page.uri
            tileSize: page.tileSize
            currentIndex: Math.max(0, images.indexOf(page.uri))
        }
    }

    GalleryListModel {
        id: images
        folderUri: page.folderUri
        held: page.slideshow !== null && page.slideshow.moving
        onModelAboutToBeReset: page.rememberPlace()
        onLoadingChanged: {
            if (loading)
                return
            if (indexOf(page.uri) >= 0)
                page.listed = true
            page.place()
        }
    }

    Binding {
        target: page.slideshow ? page.slideshow.overlay : null
        property: "changeable"
        value: App.canChange(page.folderUri)
    }

    Connections {
        target: page.slideshow ? page.slideshow.overlay : null
        onDetails: page.showDetails()
        onRemove: page.remove()
        onOpenWith: external.openWith()
        onShare: external.share()
        onMore: page.showMore()
    }

    VerticalPageBackHint {
        pageActive: page.status === PageStatus.Active
        bottomMargin: page.slideshow ? page.slideshow.overlay.toolbarSpace : 0
    }

    RemorsePopup { id: remorse }

    Notice { id: notice }

    BusyIndicator {
        anchors.centerIn: parent
        size: BusyIndicatorSize.Large
        running: external.busy
    }
}
