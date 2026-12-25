// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import "../components/viewers/PdfText.js" as PdfText

Page {
    id: page

    property string uri
    property string fileName
    property int pageCount
    property real sheetRatio: 1.5
    property int currentPage

    signal chosen(int index)

    allowedOrientations: Orientation.All

    FontMetrics {
        id: numberMetrics

        font.pixelSize: Theme.fontSizeSmall
    }

    SilicaGridView {
        id: grid

        readonly property int columns: page.isLandscape ? 5 : 3
        readonly property real sheetGap: 2 * Theme.paddingLarge
        readonly property real sheetWidth: Math.floor((width - 2 * Theme.horizontalPageMargin + sheetGap) / columns - sheetGap)
        readonly property real sheetHeight: Math.ceil(sheetWidth * page.sheetRatio)

        objectName: "pdfPagesGrid"
        anchors { top: parent.top; left: parent.left; right: parent.right; bottom: goTo.top }
        clip: true
        cellWidth: Math.floor(width / columns)
        cellHeight: sheetHeight + numberMetrics.height + 2 * Theme.paddingMedium
        model: page.pageCount
        cacheBuffer: cellHeight

        header: PageHeader {
            //% "Pages"
            title: qsTrId("lautta-viewers-pdf-pages-title")
            description: page.fileName
        }

        delegate: BackgroundItem {
            id: tile

            readonly property bool current: index === page.currentPage

            objectName: "pdfPageTile"
            width: grid.cellWidth
            height: grid.cellHeight

            Item {
                id: sheet

                objectName: "pdfPageSheet"
                x: Theme.horizontalPageMargin + (index % grid.columns) * (grid.sheetWidth + grid.sheetGap - grid.cellWidth)
                anchors {
                    top: parent.top
                    topMargin: Theme.paddingMedium
                }
                width: grid.sheetWidth
                height: grid.sheetHeight
            }

            Rectangle {
                anchors {
                    fill: thumb
                    margins: -Theme.paddingSmall
                }
                visible: tile.current
                color: "transparent"
                border.color: Theme.highlightColor
                border.width: Math.max(2, Math.round(Theme.paddingSmall / 2))
            }

            Image {
                id: thumb

                objectName: "pdfPageThumb"
                anchors {
                    horizontalCenter: sheet.horizontalCenter
                    bottom: sheet.bottom
                }
                width: status === Image.Ready ? implicitWidth : sheet.width
                height: status === Image.Ready ? implicitHeight : sheet.height
                asynchronous: true
                cache: false
                sourceSize.width: grid.sheetWidth
                source: "image://lautta-pdf-thumb/" + page.uri + "?page=" + index

                Rectangle {
                    anchors.fill: parent
                    z: -1
                    color: "white"
                    opacity: thumb.status === Image.Ready ? 1 : 0.1
                }

                BusyIndicator {
                    anchors.centerIn: parent
                    size: BusyIndicatorSize.Small
                    running: thumb.status === Image.Loading
                }

                HighlightImage {
                    anchors.centerIn: parent
                    visible: thumb.status === Image.Error
                    source: "image://theme/icon-m-document"
                }
            }

            Label {
                objectName: "pdfPageNumber"
                anchors {
                    horizontalCenter: sheet.horizontalCenter
                    top: sheet.bottom
                }
                font.pixelSize: Theme.fontSizeSmall
                color: tile.current || tile.highlighted ? Theme.highlightColor : Theme.secondaryColor
                text: index + 1
            }

            onClicked: page.chosen(index)
        }

        Component.onCompleted: positionViewAtIndex(page.currentPage, GridView.Center)

        VerticalScrollDecorator { }
    }

    TextField {
        id: goTo

        readonly property int target: PdfText.typedPage(text, page.pageCount)

        anchors.bottom: parent.bottom
        width: parent.width
        inputMethodHints: Qt.ImhDigitsOnly
        //% "Go to page"
        placeholderText: qsTrId("lautta-viewers-pdf-go-to-page")
        //% "Go to page, 1 to %1"
        label: qsTrId("lautta-viewers-pdf-go-to-page-range").arg(page.pageCount)
        errorHighlight: text !== "" && target < 0

        EnterKey.enabled: target >= 0
        EnterKey.iconSource: "image://theme/icon-m-enter-accept"
        EnterKey.onClicked: page.chosen(target)
    }
}
