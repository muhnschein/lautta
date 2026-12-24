// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components"
import "../components/viewers"
import "../dialogs"
import "../components/ErrorText.js" as ErrorText
import "../components/FileIcons.js" as FileIcons
import "../components/viewers/PdfText.js" as PdfText
import "../components/Args.js" as Args

Page {
    id: page

    property string uri
    readonly property string coverKind: "file"
    readonly property string coverUri: uri
    property real zoom: 1
    property real renderZoom: 1
    readonly property real maxZoom: 4
    readonly property string fileName: App.nameOf(uri)
    readonly property string problem: doc.problem
    readonly property bool loading: doc.loading
    readonly property int currentPage: {
        var sheet = sheetAt(view.height / 2)
        return sheet ? sheet.pageIndex + 1 : 1
    }
    property int topPage
    property real topPart
    readonly property bool hasOutline: doc.loaded && doc.outline !== "" && JSON.parse(doc.outline).length > 0
    property bool searchMode
    property alias searchText: searchField.text
    property alias document: doc
    property bool hitShown

    function sheets() {
        var out = []
        var items = view.contentItem.children
        for (var i = 0; i < items.length; ++i) {
            if (items[i].pageIndex !== undefined)
                out.push(items[i])
        }
        return out
    }

    function sheetOf(index) {
        return sheets().filter(function (sheet) { return sheet.pageIndex === index }).pop()
    }

    function sheetAt(y) {
        var x = view.width / 2
        var at = view.contentY + y
        var last = view.originY + view.contentHeight - 1
        return view.itemAt(x, at) || view.itemAt(x, at + view.spacing)
                || view.itemAt(x, Math.max(view.originY, Math.min(last, at)))
    }

    function partAt(sheet, y) {
        return (view.contentY + y - sheet.y) / sheet.height
    }

    function rememberPlace() {
        var sheet = sheetAt(0)
        if (!sheet)
            return
        topPage = sheet.pageIndex
        topPart = partAt(sheet, 0)
    }

    function step(index) {
        return doc.heightFor(index, pan.contentWidth) + view.spacing
    }

    function stackAround(anchor) {
        sheets().forEach(function (sheet) {
            var y = anchor.y
            for (var i = anchor.pageIndex; i < sheet.pageIndex; ++i)
                y += step(i)
            for (i = sheet.pageIndex; i < anchor.pageIndex; ++i)
                y -= step(i)
            sheet.y = y
        })
    }

    function scrollTo(y, sheet) {
        var i
        var end = sheet.y + sheet.height
        for (i = sheet.pageIndex + 1; i < doc.pageCount && end < y + view.height; ++i)
            end += step(i)
        var to = Math.min(y, end - view.height)
        var start = sheet.y
        for (i = sheet.pageIndex - 1; i >= 0 && start > to; --i)
            start -= step(i)
        view.contentY = Math.max(start, to)
        rememberPlace()
    }

    function zoomTo(to, x, y) {
        var z = Math.max(1, Math.min(maxZoom, to))
        var ratio = z / zoom
        var cx = (pan.contentX + x) * ratio - x
        var sheet = sheetAt(y)
        var part = sheet ? partAt(sheet, y) : 0
        zoom = z
        pan.contentX = Math.max(0, Math.min(cx, pan.contentWidth - pan.width))
        if (sheet) {
            stackAround(sheet)
            scrollTo(sheet.y + part * sheet.height - y, sheet)
        }
        settle.restart()
    }

    function fitWidth() {
        var index = topPage
        var part = topPart
        zoom = 1
        renderZoom = 1
        if (!doc.loaded)
            return
        view.positionViewAtIndex(index, ListView.Beginning)
        var sheet = sheetOf(index)
        if (!sheet)
            return
        stackAround(sheet)
        scrollTo(sheet.y + part * sheet.height, sheet)
    }

    function showPage(index, top) {
        view.positionViewAtIndex(index, ListView.Beginning)
        if (top > 0) {
            var bottom = view.originY + view.contentHeight - view.height
            view.contentY = Math.min(bottom, view.contentY + top * doc.heightFor(index, pan.contentWidth))
        }
    }

    function followLink(link) {
        if (link.page >= 0) {
            backPage = currentPage
            showPage(link.page, link.top)
        } else if (PdfText.isWebLink(link.uri)) {
            pageStack.push(linkDialog, { "url": link.uri })
        }
    }

    function showContents() {
        var contents = pageStack.push(contentsPage, {
            "fileName": fileName,
            "outline": JSON.parse(doc.outline),
            "currentPage": currentPage - 1
        })
        contents.chosen.connect(function(index) {
            pageStack.pop(page)
            showPage(index, -1)
        })
    }

    function showPages() {
        var pages = pageStack.push(pagesPage, {
            "uri": uri,
            "fileName": fileName,
            "pageCount": doc.pageCount,
            "sheetRatio": doc.sheetRatio,
            "currentPage": currentPage - 1
        })
        pages.chosen.connect(function(index) {
            pageStack.pop(page)
            showPage(index, -1)
        })
    }

    function askPassword() {
        asked = true
        wantPassword = false
        var dialog = pageStack.push(passwordDialog, { "wrong": doc.wrongPassword })
        dialog.accepted.connect(function() {
            unlocking = true
            doc.unlock(dialog.password)
            dialog.forget()
        })
    }

    function openSearch() {
        searchMode = true
        searchField.forceActiveFocus()
    }

    function closeSearch() {
        searchMode = false
        searchField.text = ""
        searchField.focus = false
        typing.stop()
        doc.stopSearch()
    }

    function startSearch() {
        hitShown = false
        doc.search(searchField.text, currentPage - 1)
    }

    function currentArea() {
        var areas = JSON.parse(doc.hitsJson(doc.currentHitPage))
        for (var i = 0; i < areas.length; ++i) {
            if (areas[i].current)
                return areas[i]
        }
        return null
    }

    function showHit() {
        var area = currentArea()
        if (!area)
            return
        var index = doc.currentHitPage
        view.positionViewAtIndex(index, ListView.Beginning)
        view.contentY += area.y * doc.heightFor(index, pan.contentWidth) - view.height / 3
        if (zoom > 1)
            pan.contentX = Math.max(0, Math.min(area.x * pan.contentWidth - pan.width / 3,
                                                pan.contentWidth - pan.width))
        view.returnToBounds()
    }

    function nextHit() {
        doc.nextHit()
        showHit()
    }

    function previousHit() {
        doc.previousHit()
        showHit()
    }

    function hitText() {
        if (doc.hitCount > 0)
            return PdfText.hit(doc.currentHit, doc.hitCount, doc.currentHitPage + 1)
        if (doc.searching)
            //% "Searching"
            return qsTrId("lautta-viewers-pdf-searching")
        return doc.searchedPages > 0 && doc.searchedPages === doc.pageCount ? PdfText.notFound(doc.pageCount) : ""
    }

    function say(kind, message) {
        notice.text = ErrorText.message(kind, { "item": fileName, "location": App.locationName(uri), "fetched": true })
        notice.show()
    }

    allowedOrientations: Orientation.All
    backNavigation: zoom <= 1
    onWidthChanged: fitWidth()

    PdfDocument {
        id: doc
        uri: page.uri

        onStateChanged: {
            if (!loading)
                page.unlocking = false
            if (loaded && lastPage > 0)
                restore.restart()
            else if (problem === "encrypted" && (!page.asked || wrongPassword)) {
                page.wantPassword = true
                askLater.restart()
            }
        }
        onSearchChanged: {
            if (page.searchMode && !page.hitShown && currentHit > 0) {
                page.hitShown = true
                page.showHit()
            }
        }
    }

    Timer {
        id: typing
        interval: 400
        onTriggered: page.startSearch()
    }

    Timer {
        id: restore
        interval: 0
        onTriggered: view.positionViewAtIndex(doc.lastPage, ListView.Beginning)
    }

    property bool asked
    property bool wantPassword
    property bool unlocking
    property int backPage
    onStatusChanged: if (status === PageStatus.Active && wantPassword) askLater.restart()
    Timer {
        id: askLater
        interval: 50
        onTriggered: {
            if (page.status !== PageStatus.Active || !page.wantPassword)
                return
            if (pageStack.busy)
                restart()
            else
                page.askPassword()
        }
    }

    onTopPageChanged: if (doc.loaded) remember.restart()
    Timer {
        id: remember
        interval: 1000
        onTriggered: doc.rememberPage(page.topPage)
    }

    Component {
        id: passwordDialog
        LockedFileDialog { }
    }

    Component {
        id: linkDialog
        PdfLinkDialog { }
    }

    Component {
        id: contentsPage
        PdfContentsPage { }
    }

    Component {
        id: pagesPage
        PdfPagesPage { }
    }

    ExternalActions {
        id: external
        uri: page.uri
        onFailed: page.say(kind, message)
    }

    Notice { id: notice }

    Timer {
        id: settle
        interval: 300
        onTriggered: page.renderZoom = page.zoom
    }

    SilicaFlickable {
        id: pulleyHost

        objectName: "pdfPulleyHost"
        anchors {
            top: parent.top
            bottom: page.searchMode ? searchBar.top : parent.bottom
            left: parent.left
            right: parent.right
        }
        contentWidth: width
        contentHeight: height

        PullDownMenu {
            MenuItem {
                visible: doc.problem === "encrypted"
                //% "Unlock"
                text: qsTrId("lautta-viewers-pdf-unlock")
                onClicked: page.askPassword()
            }
            MenuItem {
                //% "Open with"
                text: qsTrId("lautta-viewers-open-with")
                onClicked: external.openWith()
            }
            MenuItem {
                //% "Share"
                text: qsTrId("lautta-viewers-share")
                onClicked: external.share()
            }
            MenuItem {
                visible: doc.loaded && !page.searchMode
                //% "Search"
                text: qsTrId("lautta-viewers-pdf-search")
                onClicked: page.openSearch()
            }
            MenuItem {
                visible: page.hasOutline
                //% "Contents"
                text: qsTrId("lautta-viewers-pdf-contents")
                onClicked: page.showContents()
            }
            MenuItem {
                visible: doc.loaded
                //% "Pages"
                text: qsTrId("lautta-viewers-pdf-pages-menu")
                onClicked: page.showPages()
            }
        }

        PageHeader {
            id: header

            objectName: "pdfHeader"
            z: 1
            title: page.fileName
        }

        PinchArea {
            anchors {
                top: header.bottom
                bottom: parent.bottom
                left: parent.left
                right: parent.right
            }
            enabled: doc.loaded

            property real startZoom: 1

            onPinchStarted: startZoom = page.zoom
            onPinchUpdated: page.zoomTo(startZoom * pinch.scale, pinch.center.x, pinch.center.y)
            onPinchFinished: view.returnToBounds()

            SilicaFlickable {
                id: pan

                objectName: "pdfPan"
                anchors.fill: parent
                contentWidth: width * page.zoom
                contentHeight: height
                flickableDirection: Flickable.HorizontalFlick
                interactive: page.zoom > 1

                SilicaListView {
                    id: view

                    objectName: "pdfPages"
                    x: pan.contentX
                    width: pan.width
                    height: pan.height
                    model: doc.loaded ? doc.pageCount : 0
                    currentIndex: -1
                    clip: true
                    flickableDirection: Flickable.VerticalFlick
                    spacing: Theme.paddingSmall
                    onContentYChanged: page.rememberPlace()

                    delegate: PdfPage {
                        id: pdfPage
                        pageIndex: index
                        uri: page.uri
                        x: -pan.contentX
                        width: pan.contentWidth
                        height: doc.heightFor(index, pan.contentWidth)
                        fitWidth: view.width
                        zoom: page.renderZoom
                        hits: page.searchMode && doc.hitsRevision >= 0 ? JSON.parse(doc.hitsJson(index)) : []
                        onDoubleTapped: {
                            var at = mapToItem(view, tapX, tapY)
                            page.zoomTo(page.zoom > 1 ? 1 : 2.5, at.x, at.y)
                        }
                        onLinkClicked: page.followLink(link)
                        Component.onCompleted: doc.requestLinks(index)

                        Connections {
                            target: doc
                            onLinksReady: if (linkPage === pdfPage.pageIndex) pdfPage.links = JSON.parse(pageLinks)
                        }
                    }

                    VerticalScrollDecorator { }
                }

                HorizontalScrollDecorator { }
            }
        }

        ViewPlaceholder {
            enabled: doc.problem !== "" || doc.errorKind !== ""
            text: doc.problem !== ""
                  ? PdfText.problem(doc.problem)
                  : ErrorText.message(doc.errorKind, { "item": page.fileName, "location": App.locationName(page.uri), "open": true })
            //% "Pull down to open it in another app."
            hintText: doc.problem !== "" ? qsTrId("lautta-viewers-pdf-pull-hint") : ""
        }
    }

    Column {
        id: searchBar

        objectName: "pdfSearchBar"
        anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
        visible: page.searchMode

        SearchField {
            id: searchField

            width: parent.width
            //% "Search the text"
            placeholderText: qsTrId("lautta-viewers-pdf-search-placeholder")
            inputMethodHints: Qt.ImhNoPredictiveText | Qt.ImhNoAutoUppercase
            EnterKey.iconSource: "image://theme/icon-m-enter-close"
            EnterKey.onClicked: focus = false
            onTextChanged: {
                if (text.trim() === "") {
                    typing.stop()
                    doc.stopSearch()
                } else {
                    typing.restart()
                }
            }
            rightItem: IconButton {
                icon.source: "image://theme/icon-m-close"
                onClicked: page.closeSearch()
            }
        }

        Item {
            id: hitBar

            width: parent.width
            height: Theme.itemSizeMedium

            IconButton {
                anchors { left: parent.left; leftMargin: Theme.horizontalPageMargin; verticalCenter: parent.verticalCenter }
                enabled: doc.hitCount > 0
                icon.source: "image://theme/icon-m-up"
                onClicked: page.previousHit()
            }

            BusyIndicator {
                anchors { right: hitLabel.left; rightMargin: Theme.paddingMedium; verticalCenter: parent.verticalCenter }
                size: BusyIndicatorSize.ExtraSmall
                running: doc.searching
            }

            Label {
                id: hitLabel
                anchors.centerIn: parent
                font.pixelSize: Theme.fontSizeSmall
                color: Theme.highlightColor
                text: page.hitText()
            }

            IconButton {
                anchors { right: parent.right; rightMargin: Theme.horizontalPageMargin; verticalCenter: parent.verticalCenter }
                enabled: doc.hitCount > 0
                icon.source: "image://theme/icon-m-down"
                onClicked: page.nextHit()
            }
        }
    }

    MouseArea {
        id: back

        anchors {
            bottom: page.searchMode ? searchBar.top : parent.bottom
            bottomMargin: Theme.paddingLarge * 2
            horizontalCenter: parent.horizontalCenter
        }
        width: backRow.width + 2 * Theme.paddingLarge
        height: Theme.itemSizeSmall
        visible: page.backPage > 0 && doc.loaded

        onClicked: {
            page.showPage(page.backPage - 1, -1)
            page.backPage = 0
        }

        Rectangle {
            anchors.fill: parent
            radius: height / 2
            color: Theme.rgba(Theme.highlightDimmerColor, 0.9)
            border.color: back.pressed ? Theme.highlightColor : "transparent"
        }

        Row {
            id: backRow
            anchors.centerIn: parent
            spacing: Theme.paddingSmall

            AppIcon {
                anchors.verticalCenter: parent.verticalCenter
                icon: "image://theme/icon-m-back"
                color: Theme.highlightColor
            }
            Label {
                anchors.verticalCenter: parent.verticalCenter
                color: Theme.highlightColor
                //% "Back to page %1"
                text: qsTrId("lautta-viewers-pdf-back-to-page").arg(page.backPage)
            }
        }
    }

    Rectangle {
        anchors {
            bottom: back.visible ? back.top : (page.searchMode ? searchBar.top : parent.bottom)
            bottomMargin: Theme.paddingLarge * 2
            horizontalCenter: parent.horizontalCenter
        }
        width: counter.implicitWidth + 2 * Theme.paddingLarge
        height: counter.implicitHeight + Theme.paddingSmall * 2
        radius: height / 2
        color: Theme.rgba(Theme.highlightDimmerColor, 0.8)
        opacity: doc.loaded && (view.moving || hideCounter.running) ? 1 : 0
        visible: opacity > 0
        Behavior on opacity { FadeAnimation { } }

        Label {
            id: counter
            anchors.centerIn: parent
            font.pixelSize: Theme.fontSizeSmall
            color: Theme.highlightColor
            //% "Page %1 of %2"
            text: Args.fill(qsTrId("lautta-viewers-pdf-page"), page.currentPage, doc.pageCount)
        }

        Timer {
            id: hideCounter
            interval: 1200
        }

        Connections {
            target: view
            onMovingChanged: if (!view.moving) hideCounter.restart()
        }
    }

    Column {
        anchors { bottom: busy.top; bottomMargin: Theme.paddingLarge * 2; horizontalCenter: parent.horizontalCenter }
        spacing: Theme.paddingMedium
        visible: page.unlocking

        HighlightImage {
            anchors.horizontalCenter: parent.horizontalCenter
            source: page.unlocking ? FileIcons.source("lock", Theme.pixelRatio) : ""
            sourceSize.width: Theme.iconSizeLarge
            sourceSize.height: Theme.iconSizeLarge
            color: Theme.highlightColor
        }
        Label {
            anchors.horizontalCenter: parent.horizontalCenter
            font.pixelSize: Theme.fontSizeExtraLarge
            font.family: Theme.fontFamilyHeading
            color: Theme.highlightColor
            //% "Unlocking"
            text: qsTrId("lautta-viewers-pdf-unlocking")
        }
    }

    BusyIndicator {
        id: busy
        anchors.centerIn: parent
        size: BusyIndicatorSize.Large
        running: doc.loading || external.busy
    }
}
