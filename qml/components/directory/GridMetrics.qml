// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import "GridName.js" as GridName
import "../FileIcons.js" as FileIcons

Item {
    id: metrics

    readonly property int portraitColumns: 3
    readonly property real gap: Theme.paddingSmall
    readonly property real edge: Theme.horizontalPageMargin - gap
    readonly property real firstRowLead: Theme.paddingMedium
    readonly property real nameLineHeight: nameFont.lineSpacing
    readonly property real captionHeight: captionFont.lineSpacing
    readonly property real nameMargin: Theme.paddingSmall / 2

    function cellWidth(width, columns) {
        return Math.floor((width - 2 * edge) / columns)
    }

    function cellHeight(cellWidth, textHeight) {
        return cellWidth + textHeight + Theme.paddingSmall
    }

    function glyphSize(tileWidth) {
        return FileIcons.snap(tileWidth / 2)
    }

    function nameLines(name, tileWidth) {
        return GridName.lines(name, tileWidth - nameMargin, function (text) { return nameFont.advanceWidth(text) })
    }

    FontMetrics {
        id: nameFont

        font {
            family: Theme.fontFamily
            pixelSize: Theme.fontSizeExtraSmall
        }
    }

    FontMetrics {
        id: captionFont

        font {
            family: Theme.fontFamily
            pixelSize: Theme.fontSizeTiny
        }
    }
}
