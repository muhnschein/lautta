// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components/operations/Share.js" as Share
import "../dialogs"

FolderDialog {
    id: page

    property var resources: []
    property var entries: []

    readonly property var texts: Share.texts(resources)
    readonly property var readable: Share.readable(entries)
    readonly property int readableCount: readable.length
    readonly property int skippedCount: entries.length - readableCount
    readonly property string saveText: readableCount === 1
                                       //% "Save %1"
                                       ? qsTrId("lautta-share-one").arg(readable[0].name)
                                       //% "Save %n files"
                                       : qsTrId("lautta-share-count", readableCount)
    readonly property string skippedText: {
        if (skippedCount === 0)
            return ""
        if (skippedCount === 1)
            //% "%1 can't be read, skipped"
            return qsTrId("lautta-share-skipped-one").arg(Share.skipped(entries)[0].name)
        //% "%n files can't be read, skipped"
        return qsTrId("lautta-share-skipped", skippedCount)
    }

    function load() {
        var shared = Share.paths(Share.files(resources))
        entries = Share.probed(shared, JSON.parse(Operations.probeShared(JSON.stringify(shared)))).concat(texts)
        folderUri = JSON.parse(Operations.sharePlacesJson()).start
    }

    files: readableCount

    onAccepted: {
        var files = Share.uris(readable)
        if (files.length > 0)
            Operations.copyTo(JSON.stringify(files), folderUri)
        if (texts.length > 0)
            Operations.saveTexts(JSON.stringify(texts), folderUri)
        App.setSetting("share_folders", JSON.stringify(Share.remembered(folderUri, JSON.parse(App.settingsJson).share_folders)))
    }

    Component.onCompleted: load()

    leadItems: [
        SectionHeader {
            objectName: "shareCount"
            text: page.saveText
        },
        Item {
            objectName: "shareSkipped"
            visible: page.skippedCount > 0
            width: parent.width
            height: visible ? skippedLabel.height + Theme.paddingMedium : 0

            HighlightImage {
                anchors {
                    right: skippedLabel.left
                    rightMargin: Theme.paddingSmall
                    verticalCenter: skippedLabel.verticalCenter
                }
                source: "image://theme/icon-s-warning"
                color: Theme.errorColor
            }

            Label {
                id: skippedLabel

                anchors {
                    right: parent.right
                    rightMargin: Theme.horizontalPageMargin
                }
                width: Math.min(implicitWidth, parent.width - 2 * Theme.horizontalPageMargin - Theme.iconSizeSmall
                                               - Theme.paddingSmall)
                text: page.skippedText
                color: Theme.errorColor
                font.pixelSize: Theme.fontSizeSmall
                truncationMode: TruncationMode.Fade
            }
        }
    ]
}
