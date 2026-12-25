// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Nemo.Configuration 1.0
import Lautta 1.0
import "components"
import "components/FolderNames.js" as FolderNames

ApplicationWindow {
    id: window

    initialPage: App.ready ? Qt.resolvedUrl("pages/HomePage.qml") : Qt.resolvedUrl("pages/StartErrorPage.qml")
    cover: Qt.resolvedUrl("cover/CoverPage.qml")
    allowedOrientations: defaultAllowedOrientations
    _defaultLabelFormat: Text.PlainText

    ConfigurationValue {
        id: settingsStore
        key: "/apps/harbour-lautta/settings"
        defaultValue: "{}"
    }

    Connections {
        target: App
        onSettingsJsonChanged: settingsStore.value = App.settingsJson
    }

    Component.onCompleted: {
        if (!App.ready)
            return
        //% "Memory card"
        App.setVolumeNames(qsTrId("lautta-home-volume-card"),
                           //% "USB drive"
                           qsTrId("lautta-home-volume-usb"),
                           //% "Memory card or USB drive"
                           qsTrId("lautta-home-volume-any"))
        App.setFolderNames(JSON.stringify(FolderNames.standard()))
        App.loadSettings(settingsStore.value)
        App.setAppActive(Qt.application.state === Qt.ApplicationActive)
    }

    Connections {
        target: Qt.application
        onStateChanged: App.setAppActive(Qt.application.state === Qt.ApplicationActive)
    }

    HomeHandlers { }
    OperationsHandlers { }
    TransfersHandlers { }
}
