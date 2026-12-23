// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components/FileIcons.js" as FileIcons

Page {
    id: page

    property string bridgeStatus: typeof Bridge !== "undefined" ? String(Bridge.status) : "absent"
    property string bridgeVersion: typeof Bridge !== "undefined" ? String(Bridge.version) : ""
    readonly property bool hasBridge: bridgeStatus !== "absent" && bridgeStatus !== "undefined"
    readonly property string sourceUrl: "https://github.com/muhnschein/lautta"
    //% "Lautta"
    readonly property string appLine: qsTrId("lautta-app-name") + " " + App.version
    readonly property string netvfsLine: hasBridge && bridgeVersion.length > 0 ? "netvfs " + bridgeVersion : ""

    function reportProblem() {
        var versions = [appLine, netvfsLine, App.osName()]
        Clipboard.text = versions.filter(function (line) { return line.length > 0 }).join("\n")
        Qt.openUrlExternally(sourceUrl + "/issues")
    }

    function statusText() {
        switch (bridgeStatus) {
        case "ready":
            //% "Connected to netvfs bridge"
            return qsTrId("lautta-about-status-ready")
        case "connecting":
            //% "Connecting to netvfs…"
            return qsTrId("lautta-about-status-connecting")
        case "reconnecting":
            //% "Reconnecting to netvfs…"
            return qsTrId("lautta-about-status-reconnecting")
        case "unavailable":
            //% "Network locations are unavailable right now."
            return qsTrId("lautta-err-bridge-gone")
        case "consentUnknown":
            //% "Waiting for your permission"
            return qsTrId("lautta-about-status-consent-unknown")
        default:
            return ""
        }
    }

    allowedOrientations: Orientation.All

    SilicaFlickable {
        anchors.fill: parent
        contentHeight: column.height + Theme.paddingLarge

        Column {
            id: column

            width: parent.width

            PageHeader {
                //% "About"
                title: qsTrId("lautta-about-title")
            }

            Item {
                width: parent.width
                height: logo.height + Theme.paddingLarge * 2

                HighlightImage {
                    id: logo

                    objectName: "aboutIcon"
                    anchors.centerIn: parent
                    width: Theme.iconSizeExtraLarge
                    height: width
                    sourceSize.width: width
                    sourceSize.height: height
                    source: FileIcons.source("lautta", Theme.pixelRatio)
                    color: Theme.highlightColor
                }
            }

            Label {
                objectName: "appVersion"
                anchors.horizontalCenter: parent.horizontalCenter
                text: page.appLine
                font.pixelSize: Theme.fontSizeLarge
            }

            Label {
                objectName: "netvfsVersion"
                visible: text.length > 0
                anchors.horizontalCenter: parent.horizontalCenter
                text: page.netvfsLine
                color: Theme.highlightColor
                font.pixelSize: Theme.fontSizeSmall
            }

            Label {
                x: Theme.horizontalPageMargin * 2
                width: parent.width - 4 * Theme.horizontalPageMargin
                topPadding: Theme.paddingLarge
                bottomPadding: Theme.paddingLarge
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                //% "A better file manager for Sailfish OS."
                text: qsTrId("lautta-about-tagline")
            }

            SectionHeader {
                visible: page.hasBridge
                //% "Network locations"
                text: qsTrId("lautta-about-network")
            }
            DetailItem {
                visible: page.hasBridge
                //% "Status"
                label: qsTrId("lautta-about-status")
                value: page.statusText()
            }

            Item {
                width: 1
                height: Theme.paddingLarge
            }

            ValueButton {
                objectName: "sourceEntry"
                width: parent.width
                //% "Source code and licence"
                label: qsTrId("lautta-about-source-licence")
                //% "Lautta is free software under the LGPL-2.1."
                description: qsTrId("lautta-about-source-licence-description")
                onClicked: Qt.openUrlExternally(page.sourceUrl)
            }

            ValueButton {
                objectName: "reportEntry"
                width: parent.width
                //% "Report a problem"
                label: qsTrId("lautta-about-report")
                //% "The versions are copied for your report."
                description: qsTrId("lautta-about-report-description")
                onClicked: page.reportProblem()
            }
        }

        VerticalScrollDecorator { }
    }
}
