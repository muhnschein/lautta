// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components/search/IndexText.js" as IndexText

Dialog {
    id: dialog

    property Item returnTo
    property bool fast: true
    property var picked: []
    property bool seeded
    property bool onCharger: App.setting("index_on_charger") === true
    property bool onMobile: App.setting("index_on_mobile") === true
    property var servers: IndexText.servers(IndexText.rows(JSON.parse(indexInfo.statusJson || "[]")))

    function toggle(location) {
        var next = picked.filter(function (l) { return l !== location })
        if (next.length === picked.length)
            next.push(location)
        picked = next
    }

    objectName: "serverSearchSetupDialog"
    allowedOrientations: Orientation.All
    acceptDestination: returnTo
    acceptDestinationAction: PageStackAction.Pop
    onServersChanged: {
        if (!seeded && servers.length > 0) {
            picked = servers.map(function (r) { return r.location })
            seeded = true
        }
    }
    onAccepted: {
        App.setSetting("search_servers_asked", "true")
        if (!fast)
            return
        App.setSetting("index_on_charger", JSON.stringify(onCharger))
        App.setSetting("index_on_mobile", JSON.stringify(onMobile))
        servers.forEach(function (r) {
            if (picked.indexOf(r.location) >= 0)
                indexInfo.setServerIndexed(r.location, true)
        })
    }

    IndexInfo {
        id: indexInfo

        Component.onCompleted: refresh()
    }

    SilicaFlickable {
        anchors.fill: parent
        contentHeight: column.height

        Column {
            id: column

            width: parent.width
            bottomPadding: Theme.paddingLarge

            DialogHeader {
                acceptText: qsTrId("lautta-scan-adjust-done")
                //% "Back"
                cancelText: qsTrId("lautta-server-search-back")
            }

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                wrapMode: Text.Wrap
                color: Theme.highlightColor
                font.pixelSize: Theme.fontSizeExtraLarge
                font.family: Theme.fontFamilyHeading
                //% "Set up fast server search?"
                text: qsTrId("lautta-server-search-setup-question")
            }

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                topPadding: Theme.paddingSmall
                bottomPadding: Theme.paddingLarge
                wrapMode: Text.Wrap
                color: Theme.secondaryHighlightColor
                font.pixelSize: Theme.fontSizeSmall
                //% "For files on your phone or your SD card, fast search is the default."
                text: qsTrId("lautta-server-search-device-default")
            }

            TextSwitch {
                objectName: "serverSearchYes"
                automaticCheck: false
                checked: dialog.fast
                //% "Yes"
                text: qsTrId("lautta-server-search-yes")
                //% "Fast search on the servers you pick below."
                description: qsTrId("lautta-server-search-yes-hint")
                onClicked: dialog.fast = true
            }

            TextSwitch {
                objectName: "serverSearchNo"
                automaticCheck: false
                checked: !dialog.fast
                //% "No"
                text: qsTrId("lautta-server-search-no")
                //% "Each search looks through every folder on the server, one by one."
                description: qsTrId("lautta-server-search-no-hint")
                onClicked: dialog.fast = false
            }

            SectionHeader {
                text: qsTrId("lautta-home-section-servers")
            }

            Repeater {
                model: dialog.servers

                TextSwitch {
                    objectName: "serverSearchServer"
                    enabled: dialog.fast
                    automaticCheck: false
                    checked: dialog.picked.indexOf(modelData.location) >= 0
                    text: modelData.name
                    onClicked: dialog.toggle(modelData.location)
                }
            }

            SectionHeader {
                text: qsTrId("lautta-index-updates-header")
            }

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                bottomPadding: Theme.paddingMedium
                wrapMode: Text.Wrap
                color: Theme.secondaryHighlightColor
                font.pixelSize: Theme.fontSizeSmall
                opacity: dialog.fast ? 1 : Theme.opacityLow
                text: qsTrId("lautta-index-updates-explain")
            }

            TextSwitch {
                objectName: "serverSearchCharger"
                enabled: dialog.fast
                automaticCheck: false
                checked: dialog.onCharger
                text: qsTrId("lautta-index-charger")
                description: qsTrId("lautta-index-charger-hint")
                onClicked: dialog.onCharger = !dialog.onCharger
            }

            TextSwitch {
                objectName: "serverSearchMobile"
                enabled: dialog.fast
                automaticCheck: false
                checked: dialog.onMobile
                text: qsTrId("lautta-index-mobile")
                description: qsTrId("lautta-index-mobile-hint")
                onClicked: dialog.onMobile = !dialog.onMobile
            }

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                topPadding: Theme.paddingLarge
                wrapMode: Text.Wrap
                color: Theme.secondaryColor
                font.pixelSize: Theme.fontSizeExtraSmall
                //% "You can change all of this later in Settings › Search."
                text: qsTrId("lautta-server-search-later")
            }
        }

        VerticalScrollDecorator { }
    }
}
