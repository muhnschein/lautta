// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd

    property var events: []
    readonly property var nameReads: ({ "n": 0 })

    function read(value) {
        root.nameReads.n++
        return value
    }
    readonly property string docs: "lautta://user-documents/"

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function names(rep) {
        var out = []
        for (var i = 0; i < rep.count; ++i)
            out.push(rep.itemAt(i).nm)
        return out
    }

    function same(a, b, what) {
        check(JSON.stringify(a) === JSON.stringify(b), what + ": " + JSON.stringify(a) + " != " + JSON.stringify(b))
    }

    function row(rep, name) {
        for (var i = 0; i < rep.count; ++i)
            if (rep.itemAt(i).nm === name)
                return rep.itemAt(i)
        return null
    }

    function until(cond, what) {
        Wait.until(tools.pump, cond)
        check(cond(), "timed out waiting for " + what)
    }

    function has(event) {
        return function () { return root.events.indexOf(event) >= 0 }
    }

    function shows(want) {
        return function () { return !dir.loading && JSON.stringify(names(rep)) === JSON.stringify(want) }
    }

    function install(fixture, name) {
        check(tools.installFixture(Qt.resolvedUrl("fixtures/" + fixture), root.docs + name), "fixture " + name)
    }

    PickerRootsModel { id: roots }
    ViewerTools { id: tools }

    DirectoryModel {
        id: dir
        uri: root.docs
        onCreated: root.events.push("created:" + uri)
        onCreateFailed: root.events.push("createFailed:" + kind)
        onRenamed: root.events.push("renamed:" + oldUri + ">" + newUri)
        onRenameFailed: root.events.push("renameFailed:" + kind)
    }
    Repeater {
        id: rep
        model: dir
        delegate: Item {
            property string nm: root.read(name)
            property string transfer: transferState
            property bool dirRow: isDir
            property string thumb: thumbnailSource
            property string mime: mimeType
            property bool sel: selected
            property string cat: category
        }
    }

    DirectoryModel { id: other; uri: root.docs }
    DirectoryModel { id: missing; uri: "lautta://user-documents/nonexistent" }
    DirectoryModel { id: broken; uri: "not a uri" }
    PathModel { id: path; uri: root.docs + "Zeta" }
    PathModel { id: rootPath; uri: root.docs }

    function testBasics() {
        until(function () { return !dir.loading }, "listing finished")
        check(dir.count === 0 && rep.count === 0, "empty Documents")
        check(dir.errorKind === "", "no error")
        check(dir.title === "Documents" && dir.locationName === "Documents", "title at the root is the location: " + dir.title)
        check(dir.writable && dir.capabilities.indexOf("Write") >= 0, "writable local folder")
        check(dir.hasCapability("Write") && !dir.hasCapability("Nope"), "hasCapability")
        check(dir.viewMode === "list" && dir.sortKey === "name" && dir.foldersFirst, "default view settings")
        check(!dir.offline && !dir.stale && !dir.large, "plain state flags")
    }

    function testCreate() {
        dir.createFolder("Zeta")
        install("notes-crlf.txt", "alpha.txt")
        install("photo.jpg", "Beta.png")
        install("doc.md", "notes.md")
        install("data.bin", ".hidden")
        until(has("created:" + root.docs + "Zeta"), "Zeta made")
        dir.refresh()
        until(shows(["Zeta", "alpha.txt", "Beta.png", "notes.md"]), "new rows listed")
        same(names(rep), ["Zeta", "alpha.txt", "Beta.png", "notes.md"], "folders first, hidden files off")
        same(root.events, ["created:" + root.docs + "Zeta"], "created signal for the folder")
        check(dir.createFile === undefined, "no empty files: the app makes folders only")
        var z = row(rep, "Zeta")
        check(z.dirRow && z.cat === "folder", "folder row")
        check(row(rep, "alpha.txt").cat === "text", "category of a text file")
        check(row(rep, "Beta.png").thumb.indexOf("file://") === 0, "local images get a thumbnail source: " + row(rep, "Beta.png").thumb)
        check(row(rep, "notes.md").thumb === "", "no thumbnail for other files")

        dir.createFolder("Zeta")
        dir.createFolder("alpha.txt")
        dir.createFolder("bad/name")
        until(function () { return root.events.length === 4 }, "three failures reported")
        check(root.events.filter(function (e) { return e === "createFailed:AlreadyExists" }).length === 2, "name clashes are reported: " + root.events)
        check(root.events.indexOf("createFailed:InvalidName") >= 0, "invalid names are reported")
        check(dir.nameKind("Zeta") === "folder" && dir.nameKind("alpha.txt") === "file" && dir.nameKind("zzz") === "", "nameKind")
    }

    function testSortFilterHidden() {
        check(dir.setViewPrefs(JSON.stringify({ descending: true, foldersFirst: false })), "setViewPrefs accepted")
        same(names(rep), ["Zeta", "notes.md", "Beta.png", "alpha.txt"], "descending, folders mixed")
        check(dir.descending && !dir.foldersFirst, "properties follow")
        check(dir.setViewPrefs(JSON.stringify({ descending: false, foldersFirst: true, showHidden: true })), "second setViewPrefs")
        same(names(rep), ["Zeta", ".hidden", "alpha.txt", "Beta.png", "notes.md"], "hidden files shown")
        check(dir.showHidden, "showHidden property")
        check(!dir.setViewPrefs("nonsense"), "bad JSON refused")
        dir.setViewPrefs(JSON.stringify({ showHidden: false }))
        dir.filterText = "ALPHA"
        same(names(rep), ["alpha.txt"], "filter ignores case")
        dir.filterText = ""
        check(dir.count === 4, "files back")
        check(dir.setViewPrefs(JSON.stringify({ sortKey: "type" })) && dir.sortKey === "type", "sort key")
        dir.setViewPrefs(JSON.stringify({ sortKey: "name" }))
    }

    function testSelection() {
        var a = root.docs + "alpha.txt"
        var reads = root.nameReads.n
        dir.toggle(a)
        check(dir.selectedCount === 1 && row(rep, "alpha.txt").sel, "toggle selects")
        check(dir.selectedFolders === 0, "a file is not a folder: " + dir.selectedFolders)
        same(dir.selectedUris(), [a], "selectedUris")
        dir.select(root.docs + "notes.md")
        check(dir.selectedCount === 2, "select adds")
        dir.select("lautta://user-downloads/x")
        dir.toggle("garbage")
        check(dir.selectedCount === 2, "foreign and bad URIs are ignored")
        dir.toggle(a)
        check(dir.selectedCount === 1 && !row(rep, "alpha.txt").sel, "toggle deselects")
        dir.selectAll()
        check(dir.selectedCount === 4 && dir.selectedUris().length === 4, "select all")
        check(dir.selectedFolders === 1, "select all counts the one folder: " + dir.selectedFolders)
        dir.clearSelection()
        check(dir.selectedCount === 0 && dir.selectedUris().length === 0, "clear")
        check(dir.selectedFolders === 0, "clear drops the folder count")
        check(root.nameReads.n === reads, "selecting leaves names unread: " + (root.nameReads.n - reads))
        dir.setTransferState(a, "copying")
        check(row(rep, "alpha.txt").transfer === "copying", "transfer state shown")
        dir.setTransferState(a, "")
        check(row(rep, "alpha.txt").transfer === "", "transfer state gone")
        check(root.nameReads.n === reads, "a transfer leaves names unread: " + (root.nameReads.n - reads))
        check(dir.indexOf(a) === 1 && dir.indexOf(root.docs + "none") === -1, "indexOf: " + dir.indexOf(a))
        same([dir.uriAt(0), dir.uriAt(1), dir.uriAt(3)], [root.docs + "Zeta", a, root.docs + "notes.md"], "uriAt")
        check(dir.uriAt(-1) === "" && dir.uriAt(dir.count) === "", "uriAt outside the rows")
        same([dir.kindOf(root.docs + "Zeta"), dir.kindOf(a), dir.kindOf(root.docs + "none"),
              dir.kindOf("lautta://user-downloads/Zeta"), dir.kindOf("garbage")], ["folder", "file", "", "", ""], "kindOf")
        var png = root.docs + "Beta.png"
        var md = root.docs + "notes.md"
        function shareType(uris) { return dir.shareType(JSON.stringify(uris)) }
        same([shareType([png]), shareType([png, png]), shareType([a, md]), shareType([a, png]),
              shareType(["lautta://user-downloads/x.png"]), dir.shareType("garbage")],
             ["image/png", "image/png", "text/*", "application/octet-stream", "application/octet-stream",
              "application/octet-stream"], "shareType")
    }

    function testRename() {
        var a = root.docs + "alpha.txt"
        dir.rename(a, "gamma.txt")
        until(function () { return has("renamed:" + a + ">" + root.docs + "gamma.txt")()
                                   && shows(["Zeta", "Beta.png", "gamma.txt", "notes.md"])() }, "alpha.txt renamed")
        check(root.events.indexOf("renamed:" + a + ">" + root.docs + "gamma.txt") >= 0, "renamed signal: " + root.events)
        same(names(rep), ["Zeta", "Beta.png", "gamma.txt", "notes.md"], "list follows the rename")
        dir.rename(root.docs + "gamma.txt", "notes.md")
        dir.rename(root.docs + "gamma.txt", "a/b")
        until(function () { return has("renameFailed:AlreadyExists")() && has("renameFailed:InvalidName")() }, "renames refused")
        check(root.events.indexOf("renameFailed:AlreadyExists") >= 0, "rename onto an existing name fails")
        check(root.events.indexOf("renameFailed:InvalidName") >= 0, "invalid new name fails")
    }

    function testLiveUpdate() {
        install("notes-crlf.txt", "watched.txt")
        until(function () { return names(rep).indexOf("watched.txt") >= 0 }, "watched.txt listed")
        check(names(rep).indexOf("watched.txt") >= 0, "changes by others appear without refresh: " + names(rep))
        install("notes-crlf.txt", "watched2.txt")
        until(function () { return dir.count === 6 }, "watched2.txt listed")
        check(dir.count === 6, "second live update")
    }

    function testStates() {
        until(function () { return !missing.loading && !broken.loading }, "missing and broken listed")
        check(missing.errorKind === "NotFound" && missing.count === 0 && !missing.loading, "missing folder: " + missing.errorKind)
        check(broken.errorKind === "InvalidArgument" && !broken.loading, "bad URI")
        var zeta = root.docs + "Zeta"
        check(path.count === 2, "path model: " + path.count)
        check(rootPath.count === 1, "root path has one step")
        check(path.fullPath === "Documents › Zeta", "full path: " + path.fullPath)
        check(rootPath.fullPath === "Documents", "root full path")
        same(path.trail, [root.docs, zeta], "trail: the place's top folder first, the folder itself last")
        same(rootPath.trail, [root.docs], "trail of a place's top folder: itself")
    }

    function testPrefsAreGlobal() {
        dir.setViewPrefs(JSON.stringify({ viewMode: "grid", thumbnails: false }))
        check(row(rep, "Beta.png").thumb === "", "thumbnail role follows the setting")
        var again = Qt.createQmlObject('import Lautta 1.0; DirectoryModel { uri: "' + root.docs + '" }', root)
        check(again.viewMode === "list" && again.thumbnails, "setViewPrefs stores nothing")
        check(App.setSetting("view_mode", JSON.stringify("grid")), "global view mode")
        var other = Qt.createQmlObject('import Lautta 1.0; DirectoryModel { uri: "' + root.docs + 'Zeta" }', root)
        check(other.viewMode === "grid", "every folder uses the global settings")
        App.setSetting("view_mode", JSON.stringify("list"))
        dir.setViewPrefs(JSON.stringify({ viewMode: "list", thumbnails: true }))
    }

    function testOpenFoldersFollowSettings() {
        var open = Qt.createQmlObject('import Lautta 1.0; DirectoryModel { uri: "' + root.docs + 'Zeta" }', root)
        until(function () { return !open.loading }, "Zeta listed")
        check(!open.descending && open.viewMode === "list", "an open folder starts with the global settings")
        var before = names(rep)
        dir.setViewPrefs(JSON.stringify({ thumbnails: false }))
        App.setSetting("sort_descending", JSON.stringify(true))
        App.setSetting("view_mode", JSON.stringify("grid"))
        until(function () { return open.descending && open.viewMode === "grid" && dir.descending && dir.viewMode === "grid" },
              "settings reach open folders")
        check(open.descending && open.viewMode === "grid", "an open folder follows: " + open.descending + " " + open.viewMode)
        check(dir.descending && dir.viewMode === "grid", "so does the folder on screen")
        same(names(rep), [before[0]].concat(before.slice(1).reverse()), "its rows are in the new order")
        check(row(rep, "Beta.png").thumb === "", "what was set for the folder alone stays")
        otherSettingsChangeNothing()
        App.setSetting("sort_descending", JSON.stringify(false))
        App.setSetting("view_mode", JSON.stringify("list"))
        App.setSetting("remorse_seconds", JSON.stringify(5))
        until(function () { return !open.descending && open.viewMode === "list" && shows(before)() }, "settings back")
        check(!open.descending && open.viewMode === "list", "and back: " + open.viewMode)
        same(names(rep), before, "the rows are back in name order")
        dir.setViewPrefs(JSON.stringify({ thumbnails: true }))
        open.destroy()
    }

    function otherSettingsChangeNothing() {
        App.setSetting("remorse_seconds", JSON.stringify(7))
        tools.pump(300)
        check(dir.viewMode === "grid" && dir.descending, "other settings change nothing")
    }

    function testFirstListingFollowsSettings() {
        dir.setViewPrefs(JSON.stringify({ descending: true, showHidden: true }))
        var want = names(rep)
        dir.setViewPrefs(JSON.stringify({ descending: false, showHidden: false }))
        check(want.indexOf(".hidden") >= 0 && want.length > 2, "a hidden file to show: " + want)
        App.setSetting("sort_descending", JSON.stringify(true))
        App.setSetting("show_hidden", JSON.stringify(true))
        var opened = Qt.createQmlObject('import QtQuick 2.6; import Lautta 1.0; Repeater { property alias dir: m; '
            + 'model: DirectoryModel { id: m; uri: "' + root.docs + '" } delegate: Item { property string nm: name } }', root)
        until(function () { return !opened.dir.loading && opened.count === want.length }, "first listing")
        check(opened.dir.descending && opened.dir.showHidden, "settings shown")
        same(names(opened), want, "first listing in the set order, hidden files shown")
        App.setSetting("sort_descending", JSON.stringify(false))
        App.setSetting("show_hidden", JSON.stringify(false))
        until(function () { return !opened.dir.descending && !opened.dir.showHidden }, "settings back")
        opened.destroy()
    }

    function serverThumbnailsOffLeaveNoLocalPdfWithout(want) {
        check(App.setSetting("thumbnails_remote", JSON.stringify(false)), "thumbnails from servers off")
        tools.pump(300)
        check(row(rep, "Doc.pdf").thumb === want, "a local PDF is not a server's")
    }

    function testPdfThumbnails() {
        install("two-pages.pdf", "Doc.pdf")
        until(function () { return row(rep, "Doc.pdf") !== null }, "Doc.pdf listed")
        dir.refresh()
        until(function () { return !dir.loading && row(rep, "Doc.pdf") !== null }, "Doc.pdf listed again")
        var want = row(rep, "Doc.pdf").thumb
        var path = "/Documents/Doc.pdf"
        var file = want.split("#")[0]
        check(file.indexOf("file://") === 0 && file.slice(-path.length) === path,
              "a local PDF has the system's thumbnail of its file: " + want)
        same(row(rep, "Doc.pdf").mime, "application/pdf", "with the type the system draws PDFs by")
        check(row(rep, "Beta.png").thumb.indexOf("file://") === 0, "as local pictures have")
        serverThumbnailsOffLeaveNoLocalPdfWithout(want)
        App.setSetting("thumbnails_remote", JSON.stringify(true))
        dir.setViewPrefs(JSON.stringify({ thumbnails: false }))
        check(row(rep, "Doc.pdf").thumb === "", "no thumbnails in the folder: no PDF thumbnail")
        dir.setViewPrefs(JSON.stringify({ thumbnails: true }))
        check(row(rep, "Doc.pdf").thumb === want, "and on again")
    }

    function testPicker() {
        check(roots.hasRemote() === false, "no servers in a plain home")
    }

    Component.onCompleted: {
        testBasics()
        testCreate()
        testSortFilterHidden()
        testSelection()
        testRename()
        testLiveUpdate()
        testStates()
        testPrefsAreGlobal()
        testOpenFoldersFollowSettings()
        testFirstListingFollowsSettings()
        testPdfThumbnails()
        testPicker()
        reachedEnd = true
    }
}
