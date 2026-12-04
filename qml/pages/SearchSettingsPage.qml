// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components/search"
import "../components/search/IndexText.js" as IndexText

Page {
    id: page

    readonly property var indexRows: IndexText.rows(JSON.parse(indexInfo.statusJson || "[]"))
    readonly property bool hasServers: IndexText.servers(indexRows).length > 0
    readonly property string bridgeStatus: typeof Bridge !== "undefined" ? String(Bridge.status) : "absent"
    readonly property bool hasBridge: bridgeStatus !== "absent" && bridgeStatus !== "undefined"
    //% "Lautta remembers where your files are, so search finds them right away, even when a server can't be reached. It only remembers facts about each file, <b>never</b> what's inside."
    readonly property string serversIntro: qsTrId("lautta-index-explain")
    //% "Lautta remembers where the files on your phone and SD card are, so search finds them right away. It only remembers facts about each file, <b>never</b> what's inside."
    readonly property string deviceIntro: qsTrId("lautta-index-explain-device")

    objectName: "searchSettingsPage"
    allowedOrientations: Orientation.All

    IndexInfo {
        id: indexInfo

        Component.onCompleted: refresh()
    }

    SilicaFlickable {
        anchors.fill: parent
        contentHeight: column.height + Theme.paddingLarge

        Column {
            id: column

            width: parent.width

            PageHeader {
                title: qsTrId("lautta-settings-search")
            }

            SectionHeader {
                //% "Matching"
                text: qsTrId("lautta-search-settings-matching-header")
            }

            SettingSwitch {
                objectName: "searchFuzzy"
                settingKey: "search_fuzzy"
                //% "Fuzzy search"
                text: qsTrId("lautta-search-fuzzy")
                //% "Finds names that have the typed letters in order, also with other letters between them. Words can be in any order."
                description: qsTrId("lautta-search-fuzzy-hint")
            }

            SectionHeader {
                //% "Fast search"
                text: qsTrId("lautta-index-header")
            }

            Label {
                objectName: "indexIntro"
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * Theme.horizontalPageMargin
                bottomPadding: Theme.paddingLarge
                wrapMode: Text.Wrap
                textFormat: Text.StyledText
                color: Theme.secondaryHighlightColor
                font.pixelSize: Theme.fontSizeSmall
                text: page.hasServers ? page.serversIntro : page.deviceIntro
            }

            Repeater {
                model: page.indexRows

                Item {
                    objectName: "indexRow"
                    readonly property bool server: modelData.kind === "server"
                    width: column.width
                    height: server ? serverSwitch.height : line.height + Theme.paddingMedium

                    Column {
                        id: line

                        visible: !parent.server
                        x: Theme.horizontalPageMargin
                        width: parent.width - 2 * x
                        y: Theme.paddingSmall

                        Label {
                            width: parent.width
                            text: IndexText.name(modelData)
                            truncationMode: TruncationMode.Fade
                        }
                        Label {
                            width: parent.width
                            text: IndexText.status(modelData)
                            color: Theme.secondaryColor
                            font.pixelSize: Theme.fontSizeExtraSmall
                            truncationMode: TruncationMode.Fade
                        }
                    }

                    TextSwitch {
                        id: serverSwitch

                        objectName: "indexServerSwitch"
                        visible: parent.server
                        automaticCheck: false
                        checked: modelData.wanted
                        text: IndexText.name(modelData)
                        description: IndexText.status(modelData)
                        onClicked: indexInfo.setServerIndexed(modelData.location, !modelData.wanted)
                    }
                }
            }

            Label {
                objectName: "indexServersHint"
                visible: !page.hasServers && page.hasBridge
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * Theme.horizontalPageMargin
                wrapMode: Text.Wrap
                color: Theme.secondaryColor
                font.pixelSize: Theme.fontSizeSmall
                //% "Servers you add in Settings › Accounts show up here."
                text: qsTrId("lautta-index-servers-hint")
            }

            SectionHeader {
                //% "Updates"
                text: qsTrId("lautta-index-updates-header")
            }

            Label {
                objectName: "indexUpdatesIntro"
                visible: page.hasServers
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * Theme.horizontalPageMargin
                bottomPadding: Theme.paddingMedium
                wrapMode: Text.Wrap
                color: Theme.secondaryHighlightColor
                font.pixelSize: Theme.fontSizeSmall
                //% "Lautta looks for changes at most four times a day, while it is open and on Wi-Fi. If you like, it can also check more often:"
                text: qsTrId("lautta-index-updates-explain")
            }

            SettingSwitch {
                objectName: "indexOnCharger"
                settingKey: "index_on_charger"
                //% "While charging"
                text: qsTrId("lautta-index-charger")
                //% "In the background, if the phone is charging and the battery is above half."
                description: qsTrId("lautta-index-charger-hint")
            }

            SettingSwitch {
                objectName: "indexOnMobile"
                visible: page.hasServers
                settingKey: "index_on_mobile"
                //% "On mobile data"
                text: qsTrId("lautta-index-mobile")
                //% "When there is no Wi-Fi."
                description: qsTrId("lautta-index-mobile-hint")
            }
        }

        VerticalScrollDecorator { }
    }
}
