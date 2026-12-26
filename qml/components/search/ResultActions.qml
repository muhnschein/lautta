// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Sailfish.Share 1.0
import Lautta 1.0
import "../ErrorText.js" as ErrorText
import "../directory/ContextActions.js" as Actions
import "../directory/Selection.js" as Selection

Item {
    id: actions

    property QtObject results
    property bool selectionMode
    property bool selectionWaiting
    property Item moreActionsPage
    property real coveredHeight
    readonly property bool selecting: selectionMode
    readonly property QtObject model: chosen
    property var deleting: ({})

    function accessOf(uris) {
        var folder = uris.length > 0 ? App.parentUri(uris[0]) : ""
        return {
            "changeable": uris.length > 0 && uris.every(function (u) { return App.canChange(u) }),
            "readable": true,
            "writable": folder.length > 0 && uris.every(function (u) { return App.parentUri(u) === folder })
                        && App.canAddTo(folder),
            "inFolder": false
        }
    }

    function isDone(task) {
        var summary = Transfers.summaryJson(task)
        return summary.length > 0 && JSON.parse(summary).state === "completed"
    }

    function removedBy(task, urisJson) {
        if (task < 0 || isDone(task))
            results.forget(urisJson)
        else
            deleting[task] = urisJson
    }

    function taskEnded(task, ok) {
        var urisJson = deleting[task]
        delete deleting[task]
        if (ok && urisJson !== undefined)
            results.forget(urisJson)
    }

    function setSelection(state) {
        selectionMode = state.selecting
        selectionWaiting = state.waiting
    }

    function startSelection() {
        setSelection(Selection.start(results.selectedCount))
    }

    function endSelection() {
        setSelection({ "selecting": false, "waiting": false })
        results.clearSelection()
    }

    function selectionChanged() {
        var access = accessOf(results.selectedUris())
        chosen.changeable = access.changeable
        chosen.writable = access.writable
        setSelection(Selection.afterCount({ "selecting": selectionMode, "waiting": selectionWaiting },
                                          results.selectedCount))
    }

    function openDialog(path, properties) {
        var url = Qt.resolvedUrl(path)
        if (moreActionsPage && pageStack.currentPage === moreActionsPage)
            return pageStack.replace(url, properties)
        return pageStack.push(url, properties)
    }

    function settleRemorse() {
        if (remorsePopup.active)
            remorsePopup.trigger()
    }

    function remove(uris, listItem) {
        var action = function () {
            Operations.remove(JSON.stringify(uris))
        }
        var chosen = selecting && !listItem
        if (Operations.deletesPermanently(JSON.stringify(uris))) {
            var dialog = pageStack.push(Qt.resolvedUrl("../../dialogs/DeleteDialog.qml"), { "uris": uris })
            dialog.accepted.connect(function () {
                action()
                if (chosen)
                    actions.endSelection()
            })
            return
        }
        var timeout = App.setting("remorse_seconds") * 1000
        if (listItem) {
            listItem.remorseAction(qsTrId("lautta-dir-trashing"), action, timeout)
        } else {
            settleRemorse()
            remorsePopup.execute(qsTrId("lautta-dir-trashing-many", uris.length), action, timeout)
            if (chosen)
                endSelection()
        }
    }

    function share(uris) {
        var type = results.shareType(JSON.stringify(uris))
        if (uris.some(function (uri) { return !App.isLocal(uri) })) {
            var getting = openDialog("../../dialogs/OpenRemoteDialog.qml", { "uris": uris, "share": true })
            getting.fetched.connect(function (fileUrls) {
                shareAction.resources = fileUrls
                shareAction.mimeType = type
                shareAction.trigger()
            })
            return
        }
        shareAction.resources = uris.map(function (uri) { return App.localUrl(uri) })
                                    .filter(function (url) { return url.length > 0 })
        shareAction.mimeType = type
        shareAction.trigger()
    }

    function rename(info) {
        var dialog = openDialog("../../dialogs/RenameDialog.qml", { "uri": info.uri, "isDir": info.isDir })
        dialog.accepted.connect(function () {
            renamer.pendingName = dialog.newName
            renamer.rename(info.uri, dialog.newName)
        })
    }

    function showFolder(info) {
        openDialog("../../pages/DirectoryPage.qml", {
            "uri": info.folderUri || App.parentUri(info.uri), "revealUri": info.uri
        })
    }

    function moreActions(info) {
        moreActionsPage = pageStack.push(Qt.resolvedUrl("../directory/MoreActionsPage.qml"), {
            "owner": actions, "info": info, "access": accessOf([info.uri])
        })
    }

    function moreSelection() {
        var uris = results.selectedUris()
        if (uris.length === 0)
            return
        moreActionsPage = pageStack.push(Qt.resolvedUrl("../directory/MoreActionsPage.qml"), {
            "owner": actions, "info": selectionInfo(uris), "selection": true, "count": uris.length
        })
    }

    function runAction(id, uris, info, listItem) {
        switch (id) {
        case "showFolder": showFolder(info); break
        case "share": share(uris); break
        case "copy":
        case "cut":
            if (App[id](JSON.stringify(uris)))
                say(Actions.clipped(id, uris.length))
            break
        case "rename": rename(info); break
        case "delete": remove(uris, listItem); break
        case "more": moreActions(info); break
        case "compress": openDialog("../../dialogs/CompressDialog.qml", { "uris": uris, "isDir": info.isDir === true }); break
        case "extract": Operations.extract(uris[0], ""); break
        case "checksums": openDialog("../../pages/ChecksumsPage.qml", { "uri": uris[0] }); break
        case "verify": openDialog("../../pages/VerifyFilesPage.qml", { "uri": uris[0] }); break
        case "copyPath":
            var text = App.pathToCopy(uris[0])
            if (text.length === 0)
                break
            Clipboard.text = text
            say(Actions.copiedText())
            break
        case "favourite":
            openDialog("../../pages/FavouritePage.qml", { "uri": uris[0], "isDir": info.isDir !== false })
            break
        }
    }

    function say(text) {
        notice.text = text
        notice.show()
    }

    function selectionInfo(uris) {
        return { "uri": uris[0], "mimeType": "", "isDir": results.kindOf(uris[0]) === "folder" }
    }

    function runSelectionAction(id) {
        var uris = results.selectedUris()
        if (uris.length === 0)
            return
        var info = selectionInfo(uris)
        if (Selection.endsSelection(id))
            endSelection()
        runAction(id, uris, info, null)
    }

    QtObject {
        id: chosen

        property bool changeable
        property bool writable
        readonly property bool readable: true
        readonly property bool inFolder: false
        readonly property int selectedCount: actions.results ? actions.results.selectedCount : 0
        readonly property int selectedFolders: actions.results ? actions.results.selectedFolders : 0
    }

    Connections {
        target: actions.results
        onSelectionChanged: actions.selectionChanged()
    }

    Connections {
        target: Operations
        onRemoved: actions.removedBy(transferId, urisJson)
    }

    Connections {
        target: Transfers
        onFinished: actions.taskEnded(id, ok)
    }

    DirectoryModel {
        id: renamer

        property string pendingName

        onRenamed: actions.results.replaceUri(oldUri, newUri)
        onRenameFailed: {
            actions.say(ErrorText.message(kind, { "item": pendingName, "location": App.locationName(uri) }))
        }
    }

    RemorsePopup { id: remorsePopup }

    ShareAction { id: shareAction }

    Notice {
        id: notice

        verticalOffset: -actions.coveredHeight
    }
}
