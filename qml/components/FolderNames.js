// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

function standard() {
    var names = {}
    //% "Documents"
    names["user-documents"] = qsTrId("lautta-folder-documents")
    //% "Downloads"
    names["user-downloads"] = qsTrId("lautta-folder-downloads")
    //% "Pictures"
    names["user-pictures"] = qsTrId("lautta-folder-pictures")
    //% "Music"
    names["user-music"] = qsTrId("lautta-folder-music")
    //% "Videos"
    names["user-videos"] = qsTrId("lautta-folder-videos")
    //% "Public"
    names["user-public"] = qsTrId("lautta-folder-public")
    //% "Playlists"
    names["user-playlists"] = qsTrId("lautta-folder-playlists")
    return names
}
