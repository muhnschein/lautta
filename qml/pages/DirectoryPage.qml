// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components/directory"
import "../components/directory/PathNav.js" as PathNav

Page {
    id: page

    property string uri
    property string archiveSource
    property string revealUri
    property int openId: -1
    property bool shown
    property bool abandoned
    property var askedPassword: null
    readonly property bool opening: uri.length === 0 && archiveSource.length > 0
    readonly property Item view: loader.item
    readonly property real coveredHeight: view ? view.coveredHeight : 0
    readonly property string coverKind: view && view.gridMode ? "grid" : "list"
    readonly property string coverTitle: App.nameOf(opening ? archiveSource : uri)
    readonly property var coverModel: view ? view.model : null
    readonly property var trail: view ? view.trail : []

    function pagesBelow() {
        var pages = []
        pageStack.find(function (candidate) {
            pages.push(candidate)
            return false
        })
        return pages
    }

    function goTo(target) {
        var pages = pagesBelow()
        var step = PathNav.plan(pages.map(function (candidate) { return candidate.trail || [] }), target)
        if (step.pop !== undefined)
            pageStack.pop(pages[step.pop])
        else
            pageStack.replaceAbove(pages[step.replace + 1] || null, Qt.resolvedUrl("DirectoryPage.qml"), { "uri": target })
    }

    function goHome() {
        var pages = pagesBelow()
        pageStack.pop(pages[pages.length - 1])
    }

    function reveal() {
        var index = view && revealUri.length > 0 ? view.model.indexOf(revealUri) : -1
        if (index < 0)
            return
        view.showIndex(index)
        if (status !== PageStatus.Active)
            return
        view.pointOut([revealUri])
        revealUri = ""
    }

    function leave() {
        abandoned = true
        if (status === PageStatus.Active)
            pageStack.pop()
    }

    function askPassword() {
        var wrong = askedPassword.wrong
        askedPassword = null
        var dialog = pageStack.push(Qt.resolvedUrl("../dialogs/LockedFileDialog.qml"), { "wrong": wrong })
        dialog.accepted.connect(function () {
            page.openId = Operations.openArchive(page.archiveSource, dialog.password)
            dialog.forget()
        })
        dialog.rejected.connect(function () { page.abandoned = true })
    }

    allowedOrientations: Orientation.All

    Component.onCompleted: {
        if (opening)
            openId = Operations.openArchive(archiveSource, "")
        else
            Operations.holdArchive(uri)
    }
    Component.onDestruction: {
        if (opening)
            Operations.cancelArchiveOpen(openId)
        else
            Operations.releaseArchive(uri)
    }

    onStatusChanged: {
        if (status !== PageStatus.Active)
            return
        if (abandoned || askedPassword) {
            settleLater.restart()
            return
        }
        if (shown && view)
            view.model.revisit()
        reveal()
        shown = true
    }

    Timer {
        id: settleLater
        interval: 50
        onTriggered: {
            if (page.status !== PageStatus.Active)
                return
            if (pageStack.busy)
                restart()
            else if (page.abandoned)
                pageStack.pop()
            else if (page.askedPassword)
                page.askPassword()
        }
    }

    Connections {
        target: page.opening ? Operations : null
        onArchiveOpened: {
            if (uri !== page.archiveSource)
                return
            Operations.holdArchive(rootUri)
            page.uri = rootUri
        }
        onArchiveOpenFailed: {
            if (uri === page.archiveSource)
                page.leave()
        }
        onLocked: {
            if (uri !== page.archiveSource || action !== "open")
                return
            page.askedPassword = { "wrong": wrong }
            if (page.status === PageStatus.Active)
                page.askPassword()
        }
    }

    Connections {
        target: page.revealUri.length > 0 && page.view ? page.view.model : null
        onStateChanged: page.reveal()
    }

    Connections {
        target: Qt.application
        onStateChanged: {
            if (Qt.application.state === Qt.ApplicationActive && page.status === PageStatus.Active && page.view)
                page.view.model.revisit()
        }
    }

    SilicaFlickable {
        anchors.fill: parent
        visible: page.opening

        PageHeader {
            title: page.coverTitle
        }

        BusyIndicator {
            anchors.centerIn: parent
            size: BusyIndicatorSize.Large
            running: page.opening
        }
    }

    Loader {
        id: loader

        anchors.fill: parent
        active: !page.opening
        sourceComponent: DirectoryView {
            uri: page.uri
            onOpenFolder: {
                model.makeWay()
                pageStack.push(Qt.resolvedUrl("DirectoryPage.qml"), { "uri": uri })
            }
            onAncestorPicked: page.goTo(uri)
            onHomePicked: page.goHome()
        }
    }
}
