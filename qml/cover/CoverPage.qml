// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components"

CoverBackground {
    id: cover

    property bool live: status === Cover.Active
    property bool appActive: Qt.application.state === Qt.ApplicationActive
    property bool keep
    onLiveChanged: {
        if (live)
            keep = true
    }
    onAppActiveChanged: {
        if (appActive)
            keep = false
    }
    readonly property var source: {
        if (typeof pageStack === "undefined" || !pageStack || !pageStack.currentPage)
            return null
        return pageStack.find(function (page) { return page.coverKind !== undefined })
    }
    readonly property alias tasks: transferCover
    readonly property bool transferring: transferCover.active
    readonly property string kind: transferring ? "tasks" : (source ? source.coverKind : "")
    readonly property bool atHome: source !== null && source.coverKind === "home" && pageStack.currentPage === source
    readonly property alias actions: actionList
    readonly property alias homeActions: homeActionList
    readonly property alias homeAction: homeAction
    readonly property alias searchAction: searchAction
    readonly property alias homeSearchAction: homeSearchAction
    readonly property real actionRoom: (actionList.enabled || homeActionList.enabled) && coverActionArea ? coverActionArea.height : 0

    function told(name, fallback) {
        return source && source[name] !== undefined ? source[name] : fallback
    }

    function homeIcon(scheme) {
        return Qt.resolvedUrl(scheme === Theme.DarkOnLight ? "home-filled-black.svg" : "home-filled-white.svg")
    }

    function home() {
        return pageStack.find(function (page) { return page.coverKind === "home" })
    }

    function popHome() {
        var start = home()
        if (start && pageStack.currentPage !== start)
            pageStack.pop(start, PageStackAction.Immediate)
    }

    function goHome() {
        popHome()
        __silica_applicationwindow_instance.activate()
    }

    function openSearch() {
        var top = pageStack.currentPage
        if (!top || top.objectName !== "searchPage" || top.rootUri !== "") {
            popHome()
            pages.push(Qt.resolvedUrl("../pages/SearchPage.qml"), {})
        }
        __silica_applicationwindow_instance.activate()
    }

    PageQueue {
        id: pages
    }

    CoverActionList {
        id: actionList

        enabled: !cover.transferring && cover.source !== null && !cover.atHome

        CoverAction {
            id: homeAction

            iconSource: cover.homeIcon(Theme.colorScheme)
            onTriggered: cover.goHome()
        }
        CoverAction {
            id: searchAction

            iconSource: "image://theme/icon-cover-search"
            onTriggered: cover.openSearch()
        }
    }

    CoverActionList {
        id: homeActionList

        enabled: !cover.transferring && cover.atHome

        CoverAction {
            id: homeSearchAction

            iconSource: "image://theme/icon-cover-search"
            onTriggered: cover.openSearch()
        }
    }

    TransferCover {
        id: transferCover

        anchors.fill: parent
        visible: active
    }

    CoverHeader {
        visible: cover.kind === ""
        //% "Lautta"
        text: qsTrId("lautta-app-name")
    }

    Loader {
        objectName: "coverContent"
        anchors.fill: parent
        active: (cover.live || (cover.keep && !cover.appActive)) && cover.source !== null
        sourceComponent: cover.kind === "home" ? lanes : (cover.kind === "grid" || cover.kind === "list" ? folder : (cover.kind === "file" ? file : null))
    }

    Component {
        id: lanes

        CoverLanes {
            room: cover.actionRoom
        }
    }

    Component {
        id: file

        CoverFile {
            uri: cover.told("coverUri", "")
        }
    }

    Component {
        id: folder

        Item {
            readonly property bool rows: cover.kind === "list"
            readonly property var items: cover.told("coverModel", null)
            readonly property int count: rows ? lines.count : tiles.count

            CoverHeader {
                id: header

                text: cover.told("coverTitle", "")
            }
            CoverGrid {
                id: tiles

                objectName: "coverGrid"
                anchors {
                    top: header.bottom
                    topMargin: Theme.paddingLarge
                    left: parent.left
                    right: parent.right
                    bottom: parent.bottom
                    bottomMargin: cover.actionRoom
                }
                model: parent.rows ? null : parent.items
            }
            CoverList {
                id: lines

                objectName: "coverList"
                y: header.y + header.height + Theme.paddingLarge
                width: parent.width
                height: parent.height - y - cover.actionRoom
                model: parent.rows ? parent.items : null
            }
            Label {
                objectName: "coverEmpty"
                visible: parent.count === 0 && parent.items !== null && parent.items.loading !== true
                anchors.centerIn: parent
                anchors.verticalCenterOffset: -cover.actionRoom / 2
                width: parent.width - 2 * Theme.paddingMedium
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                //% "No files"
                text: qsTrId("lautta-dir-empty")
                font.pixelSize: Theme.fontSizeLarge
                color: Theme.highlightColor
                opacity: Theme.opacityHigh
            }
        }
    }
}
