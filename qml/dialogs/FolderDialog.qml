// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components"
import "../components/directory"
import "../components/ErrorText.js" as ErrorText
import "../components/FileIcons.js" as FileIcons
import "../components/home/HomeText.js" as HomeText
import "../components/operations/Share.js" as Share

Dialog {
    id: page

    property string folderUri
    property var recent: JSON.parse(Operations.sharePlacesJson()).recent
    property int files: 1
    property alias leadItems: lead.data

    function rootStatus(status, attention, name) {
        if (attention === "auth-failed")
            return qsTrId("lautta-attention-auth-title")
        if (attention === "server-identity-changed")
            return qsTrId("lautta-attention-identity-title")
        return status === "offline" ? ErrorText.message("NetworkUnreachable", { "location": name }) : ""
    }

    allowedOrientations: Orientation.All
    canAccept: Share.canSave(files, folderUri, view.model.writable, view.model.loading, view.model.errorKind)

    PickerRootsModel {
        id: roots
    }

    DirectoryView {
        id: view

        objectName: "shareView"
        anchors.fill: parent
        picking: true
        uri: page.folderUri
        //% "Locations"
        rootTitle: qsTrId("lautta-share-locations")
        onOpenFolder: page.folderUri = uri
        onAncestorPicked: page.folderUri = uri
        onHomePicked: page.folderUri = ""
    }

    Column {
        id: lead

        objectName: "shareLead"
        parent: view.leadArea
        width: parent.width

        DialogHeader {
            dialog: page
            //% "Save here"
            acceptText: qsTrId("lautta-share-accept")
        }
    }

    SilicaListView {
        id: places

        objectName: "sharePlaces"
        parent: view.placesArea
        anchors.fill: parent
        clip: true
        model: roots

        header: Column {
            width: places.width

            SectionHeader {
                objectName: "shareRecentTitle"
                visible: page.recent.length > 0
                //% "Saved here lately"
                text: qsTrId("lautta-share-recent")
            }

            Repeater {
                model: page.recent

                ListItem {
                    id: lately

                    objectName: "shareRecent"
                    contentHeight: Theme.itemSizeMedium
                    onClicked: page.folderUri = modelData.uri

                    AppIcon {
                        id: latelyIcon

                        anchors {
                            left: parent.left
                            leftMargin: Theme.horizontalPageMargin
                            verticalCenter: parent.verticalCenter
                        }
                        icon: "image://theme/icon-m-history"
                        highlighted: lately.highlighted
                    }

                    Column {
                        anchors {
                            left: latelyIcon.right
                            leftMargin: Theme.paddingLarge
                            right: parent.right
                            rightMargin: Theme.horizontalPageMargin
                            verticalCenter: parent.verticalCenter
                        }

                        Label {
                            width: parent.width
                            text: modelData.name
                            color: lately.highlighted ? Theme.highlightColor : Theme.primaryColor
                            truncationMode: TruncationMode.Fade
                        }

                        PlaceLabel {
                            visible: text.length > 0
                            width: parent.width
                            text: modelData.place
                            remote: modelData.remote
                            color: lately.highlighted ? Theme.secondaryHighlightColor : Theme.secondaryColor
                        }
                    }
                }
            }
        }

        section.property: "kind"
        section.delegate: SectionHeader {
            text: HomeText.sectionTitle(Share.sectionOf(section))
        }

        delegate: ListItem {
            id: place

            readonly property string status: page.rootStatus(model.status, model.attention, model.name)

            objectName: "sharePlace"
            contentHeight: status.length > 0 ? Theme.itemSizeMedium : Theme.itemSizeSmall
            enabled: model.selectable && model.writable
            opacity: enabled ? 1 : Theme.opacityLow
            onClicked: page.folderUri = model.uri

            AppIcon {
                id: placeIcon

                anchors {
                    left: parent.left
                    leftMargin: Theme.horizontalPageMargin
                    verticalCenter: parent.verticalCenter
                }
                icon: FileIcons.sized(model.icon, iconSize)
                highlighted: place.highlighted
            }

            Column {
                anchors {
                    left: placeIcon.right
                    leftMargin: Theme.paddingLarge
                    right: parent.right
                    rightMargin: Theme.horizontalPageMargin
                    verticalCenter: parent.verticalCenter
                }

                Label {
                    width: parent.width
                    text: model.name
                    color: place.highlighted ? Theme.highlightColor : Theme.primaryColor
                    truncationMode: TruncationMode.Fade
                }

                Label {
                    visible: place.status.length > 0
                    width: parent.width
                    text: place.status
                    font.pixelSize: Theme.fontSizeExtraSmall
                    color: Theme.secondaryColor
                    truncationMode: TruncationMode.Fade
                }
            }
        }

        VerticalScrollDecorator { }
    }
}
