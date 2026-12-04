// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components/FileIcons.js" as FileIcons

Dialog {
    id: dialog

    property Item returnTo

    objectName: "serverSearchIntroDialog"
    allowedOrientations: Orientation.All
    acceptDestination: Qt.resolvedUrl("ServerSearchSetupDialog.qml")
    acceptDestinationProperties: ({ "returnTo": dialog.returnTo })
    onRejected: App.setSetting("search_servers_asked", "true")

    SilicaFlickable {
        anchors.fill: parent
        contentHeight: column.height

        Column {
            id: column

            width: parent.width
            bottomPadding: Theme.paddingLarge

            DialogHeader {
                acceptText: qsTrId("lautta-add-next")
                //% "Not now"
                cancelText: qsTrId("lautta-server-search-not-now")
            }

            HighlightImage {
                anchors.horizontalCenter: parent.horizontalCenter
                source: FileIcons.source("search-servers", Theme.pixelRatio)
                sourceSize.width: Theme.iconSizeExtraLarge
                sourceSize.height: Theme.iconSizeExtraLarge
                color: Theme.highlightColor
            }

            Label {
                objectName: "serverSearchTitle"
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                topPadding: Theme.paddingLarge
                bottomPadding: Theme.paddingLarge
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                color: Theme.highlightColor
                font.pixelSize: Theme.fontSizeExtraLarge
                font.family: Theme.fontFamilyHeading
                //% "Lautta can search your servers faster, too."
                text: qsTrId("lautta-server-search-title")
            }

            Repeater {
                model: [
                    //% "Find files right away"
                    { "icon": "gauge", "title": qsTrId("lautta-server-search-fast-title"),
                      //% "Lautta remembers where your files are on your servers."
                      "text": qsTrId("lautta-server-search-fast") },
                    //% "Everything stays on your phone"
                    { "icon": "shield", "title": qsTrId("lautta-server-search-private-title"),
                      //% "Lautta only remembers facts about the file, <b>never</b> what's inside."
                      "text": qsTrId("lautta-server-search-private") },
                    //% "Initial setup takes a moment"
                    { "icon": "bricks", "title": qsTrId("lautta-server-search-setup-title"),
                      //% "Initial setup runs in the background, takes a few minutes to an hour, and uses more battery during that time."
                      "text": qsTrId("lautta-server-search-setup") },
                    //% "Updates are quick and efficient"
                    { "icon": "leaf", "title": qsTrId("lautta-server-search-updates-title"),
                      //% "Lautta checks for changes at most four times a day, and only while it is open and on Wi-Fi."
                      "text": qsTrId("lautta-server-search-updates") }
                ]

                Item {
                    objectName: "serverSearchPoint"
                    width: column.width
                    height: Math.max(glyph.height, words.height) + Theme.paddingLarge

                    HighlightImage {
                        id: glyph

                        x: Theme.horizontalPageMargin
                        source: FileIcons.source(modelData.icon, Theme.pixelRatio)
                        sourceSize.width: Theme.iconSizeMedium
                        sourceSize.height: Theme.iconSizeMedium
                        color: Theme.highlightColor
                    }

                    Column {
                        id: words

                        x: glyph.x + glyph.width + Theme.paddingLarge
                        width: parent.width - x - Theme.horizontalPageMargin

                        Label {
                            width: parent.width
                            wrapMode: Text.Wrap
                            color: Theme.highlightColor
                            text: modelData.title
                        }

                        Label {
                            width: parent.width
                            wrapMode: Text.Wrap
                            textFormat: Text.StyledText
                            color: Theme.secondaryHighlightColor
                            font.pixelSize: Theme.fontSizeSmall
                            text: modelData.text
                        }
                    }
                }
            }
        }

        VerticalScrollDecorator { }
    }
}
