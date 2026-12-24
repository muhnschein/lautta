// SPDX-FileCopyrightText: 2013-2023 Jolla Ltd.
// SPDX-FileCopyrightText: 2020 Open Mobile Platform LLC.
// SPDX-FileCopyrightText: 2024-2025 Jolla Mobile Ltd
//
// SPDX-License-Identifier: BSD-3-Clause
//
// sailfish-components-gallery's src/ImageViewer.qml, adapted for lautta
// (PRV-4, see LAUTTA.md): it zooms with lautta's ZoomableFlickable, which
// also has the tap area (and a double tap), images come upright from
// image://lautta-file/ instead of through ImageMetadata, and the error
// text is lautta's.
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import ".."
import "../../ErrorText.js" as ErrorText

ZoomableFlickable {
    id: flickable

    property alias source: photo.source
    property alias uri: serverWait.uri
    property alias placeholder: placeholderImage.source
    property alias tile: tileImage.source
    property int tileSize

    property bool active: true
    readonly property bool _active: active || viewMoving
    readonly property bool error: photo.status == Image.Error
    readonly property bool waitsForServer: photo.status === Image.Loading && serverWait.errorKind !== ""
    readonly property bool settled: photo.status === Image.Ready || photo.status === Image.Error

    property alias photo: photo
    property alias largePhoto: largePhoto

    onAboutToZoom: {
        if (largePhoto.source != photo.source) {
            largePhoto.source = photo.source
        }
    }

    scrollDecoratorColor: Theme.lightPrimaryColor

    zoomEnabled: photo.status == Image.Ready
    maximumZoom: Math.max(Screen.width, Screen.height) / 200
                 * Math.max(1.0, photo.implicitWidth > 0 ? largePhoto.implicitHeight / photo.implicitHeight
                                                         : 1.0)

    on_ActiveChanged: {
        if (!_active) {
            resetZoom()
            largePhoto.source = ""
        }
    }

    implicitContentWidth: photo.implicitWidth
    implicitContentHeight: photo.implicitHeight

    ServerWait { id: serverWait }

    InfoLabel {
        objectName: "waitLabel"
        parent: flickable
        anchors.verticalCenter: parent.verticalCenter
        text: ErrorText.message(serverWait.errorKind, { "location": App.locationName(flickable.uri), "open": true })
        visible: flickable.waitsForServer
    }

    Image {
        id: placeholderImage

        objectName: "placeholderImage"
        opacity: flickable.waitsForServer ? Theme.opacityLow : 1.0
        // Content is the photo's size, none until it loads: the view's size instead, under it.
        parent: flickable
        z: -1
        anchors.fill: parent
        fillMode: Image.PreserveAspectFit
        asynchronous: true
        cache: false
        visible: status === Image.Ready && photo.opacity < 1 && photo.status !== Image.Error
    }

    Image {
        id: tileImage

        objectName: "tileImage"
        // Square crop of the photo's middle, at its place: the shorter side of the placeholder's
        // shape. Drawn by tileFill only.
        parent: flickable
        z: -2
        anchors.centerIn: parent
        width: Math.min(placeholderImage.paintedWidth, placeholderImage.paintedHeight)
        height: width
        sourceSize.width: flickable.tileSize
        sourceSize.height: flickable.tileSize
        asynchronous: true
        cache: false
        visible: placeholderImage.visible && status === Image.Ready
    }

    // Under a camera preview: fills the placeholder's shape from the tile.
    TileFill {
        objectName: "tileFill"
        parent: flickable
        z: -2
        anchors.centerIn: parent
        width: placeholderImage.paintedWidth
        height: placeholderImage.paintedHeight
        tile: tileImage
        visible: tileImage.visible
    }

    Image {
        id: photo

        property var errorLabel
        objectName: "zoomableImage"

        anchors.fill: parent
        smooth: !(movingVertically || movingHorizontally)
        // The screen: provider decodes at the size shown either way up. Same as ViewerPrefetch,
        // which starts it; kept in Qt's cache for swipes back.
        sourceSize.width: Screen.width
        sourceSize.height: Screen.height
        fillMode: Image.PreserveAspectFit
        visible: largePhoto.status !== Image.Ready
        asynchronous: true
        autoTransform: true

        onStatusChanged: {
            if (status == Image.Error) {
                errorLabel = errorLabelComponent.createObject(flickable)
            }
        }

        onSourceChanged: {
            if (errorLabel) {
                errorLabel.destroy()
                errorLabel = null
            }

            resetZoom()
        }

        opacity: status == Image.Ready ? 1 : 0
        Behavior on opacity { FadeAnimation{} }
    }

    Image {
        id: largePhoto

        sourceSize {
            width: 3264
            height: 3264
        }
        cache: false
        asynchronous: true
        autoTransform: true
        anchors.fill: parent
    }

    BusyIndicator {
        running: photo.status === Image.Loading && !flickable.waitsForServer && !delayBusyIndicator.running
                 && placeholderImage.status !== Image.Ready
        size: BusyIndicatorSize.Large
        anchors.centerIn: parent
        parent: flickable

        Timer {
            id: delayBusyIndicator

            running: photo.status === Image.Loading
            interval: 1000
        }
    }

    Component {
        id: errorLabelComponent

        InfoLabel {
            //% "Can't show this image"
            text: qsTrId("lautta-viewers-image-error")
            anchors.verticalCenter: parent.verticalCenter
            opacity: photo.status == Image.Error ? 1.0 : 0.0
            Behavior on opacity { FadeAnimator {}}
        }
    }
}
