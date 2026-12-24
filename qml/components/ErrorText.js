// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library
.import "Args.js" as Args
.import Sailfish.Silica 1.0 as Silica

function _size(bytes) {
    return Silica.Format.formatFileSize(bytes)
}

function _pick(subject, named, unnamed) {
    return subject ? named.arg(subject) : unnamed
}

function message(kind, context) {
    var c = context || {}
    var loc = c.location || ""
    var item = c.item || ""
    switch (kind) {
    case "AuthFailed":
        return _pick(loc,
                     //% "The server didn't accept the sign-in for %1."
                     qsTrId("lautta-err-auth-failed"),
                     //% "The server didn't accept the sign-in."
                     qsTrId("lautta-err-auth-failed-unnamed"))
    case "ServerIdentityChanged":
        return _pick(loc,
                     //% "%1 is not presenting the identity saved for it. If you didn't reinstall or change this server, someone may be intercepting the connection."
                     qsTrId("lautta-err-identity-changed"),
                     //% "The server is not presenting the identity saved for it. If you didn't reinstall or change it, someone may be intercepting the connection."
                     qsTrId("lautta-err-identity-changed-unnamed"))
    case "ServerIdentityUnknown":
        return _pick(loc,
                     //% "Can't confirm that this is really %1. Its certificate may have expired, or a public Wi-Fi may want you to sign in first."
                     qsTrId("lautta-err-identity-unknown"),
                     //% "Can't confirm that this is really your server. Its certificate may have expired, or a public Wi-Fi may want you to sign in first."
                     qsTrId("lautta-err-identity-unknown-unnamed"))
    case "SecurityPolicy":
        return _pick(loc,
                     //% "%1 doesn't meet the account's security settings."
                     qsTrId("lautta-err-security-policy"),
                     //% "The server doesn't meet the account's security settings."
                     qsTrId("lautta-err-security-policy-unnamed"))
    case "NoSpace":
        return _noSpace(c.open || c.fetched ? "" : loc, c)
    case "FileTooLarge":
        return _pick(loc,
                     //% "Files over 4 GB don't fit on %1."
                     qsTrId("lautta-err-file-too-large"),
                     //% "Files over 4 GB don't fit on this drive."
                     qsTrId("lautta-err-file-too-large-unnamed"))
    case "PermissionDenied":
        if (c.open)
            return _pick(item || loc,
                         //% "You don't have permission to open %1."
                         qsTrId("lautta-err-permission-open"),
                         //% "You don't have permission to open this."
                         qsTrId("lautta-err-permission-open-unnamed"))
        return _pick(item || loc,
                     //% "You don't have permission to change %1."
                     qsTrId("lautta-err-permission"),
                     //% "You don't have permission to change this."
                     qsTrId("lautta-err-permission-unnamed"))
    case "Locked":
        return _pick(item,
                     //% "%1 is open elsewhere."
                     qsTrId("lautta-err-locked"),
                     //% "The item is open elsewhere."
                     qsTrId("lautta-err-locked-unnamed"))
    case "ConnectionLost":
        if (c.open)
            return message("NetworkUnreachable", c)
        return _pick(loc,
                     //% "Connection to %1 was lost. Try again."
                     qsTrId("lautta-err-connection-lost"),
                     //% "The connection was lost. Try again."
                     qsTrId("lautta-err-connection-lost-unnamed"))
    case "NetworkUnreachable":
    case "TimedOut":
        if (c.relists)
            return _pick(loc,
                         //% "Opens by itself once %1 is back."
                         qsTrId("lautta-dir-err-unreachable-hint"),
                         //% "Opens by itself once the server is back."
                         qsTrId("lautta-dir-err-unreachable-hint-unnamed"))
        return _pick(loc,
                     //% "Can't reach %1."
                     qsTrId("lautta-err-unreachable"),
                     //% "Can't reach the server."
                     qsTrId("lautta-err-unreachable-unnamed"))
    case "Unsupported":
        return _pick(loc,
                     //% "%1 can't do this."
                     qsTrId("lautta-err-unsupported"),
                     //% "This location can't do this."
                     qsTrId("lautta-err-unsupported-unnamed"))
    case "DriveUnreadable":
        //% "The phone can't read this drive."
        return qsTrId("lautta-err-drive-unreadable")
    case "NotAFile":
        return _pick(item,
                     //% "%1 is a pipe or a device, not a file."
                     qsTrId("lautta-err-not-a-file"),
                     //% "This is a pipe or a device, not a file."
                     qsTrId("lautta-err-not-a-file-unnamed"))
    case "NotPlayable":
        return _pick(item,
                     //% "Can't play %1."
                     qsTrId("lautta-err-not-playable"),
                     //% "Can't play this file."
                     qsTrId("lautta-err-not-playable-unnamed"))
    case "PartlyPlayable":
        //% "Can't play all of this file."
        return qsTrId("lautta-err-partly-playable")
    case "BridgeUnavailable":
        //% "Network locations are unavailable right now."
        return qsTrId("lautta-err-bridge-gone")
    case "AppUpdated":
        //% "Lautta was updated. Close it and open it again."
        return qsTrId("lautta-err-app-updated")
    case "LocationGone":
        return _pick(loc,
                     //% "%1 is no longer connected."
                     qsTrId("lautta-err-location-gone"),
                     //% "The server is no longer connected."
                     qsTrId("lautta-err-location-gone-unnamed"))
    case "PasswordRequired":
        return _pick(item,
                     //% "%1 is locked. Open it and enter its password."
                     qsTrId("lautta-err-password-required"),
                     //% "The file is locked. Open it and enter its password."
                     qsTrId("lautta-err-password-required-unnamed"))
    case "WrongPassword":
        return _pick(item,
                     //% "Wrong password for %1."
                     qsTrId("lautta-err-wrong-password"),
                     //% "Wrong password."
                     qsTrId("lautta-err-wrong-password-unnamed"))
    case "TooMuchMemory":
        return _pick(item,
                     //% "Can't open %1. It needs more memory than Lautta allows."
                     qsTrId("lautta-err-too-much-memory"),
                     //% "Can't open this file. It needs more memory than Lautta allows."
                     qsTrId("lautta-err-too-much-memory-unnamed"))
    case "UnknownPacking":
        return _pick(item,
                     //% "Can't open %1. It's packed in a way Lautta can't read."
                     qsTrId("lautta-err-unknown-packing"),
                     //% "Can't open this file. It's packed in a way Lautta can't read."
                     qsTrId("lautta-err-unknown-packing-unnamed"))
    case "LinkLoop":
        //% "This folder leads back into a folder that contains it, so Lautta skipped it."
        return qsTrId("lautta-err-link-loop")
    case "LinkOutside":
        //% "This is a link to something outside what you chose, so Lautta skipped it."
        return qsTrId("lautta-err-link-outside")
    case "SourceChanged":
        return _pick(item,
                     //% "%1 changed while Lautta was copying it. Try again when no other app is changing it."
                     qsTrId("lautta-err-source-changed"),
                     //% "The file changed while Lautta was copying it. Try again when no other app is changing it."
                     qsTrId("lautta-err-source-changed-unnamed"))
    case "NotCopied":
        //% "This wasn't copied, so Lautta kept it. Try again to delete it anyway."
        return qsTrId("lautta-err-not-copied")
    case "Sandbox":
        //% "Lautta isn't allowed to read this file."
        return qsTrId("lautta-err-sandbox")
    case "NotFound":
        return _pick(item || loc,
                     //% "%1 no longer exists."
                     qsTrId("lautta-err-not-found"),
                     //% "The item no longer exists."
                     qsTrId("lautta-err-not-found-unnamed"))
    case "AlreadyExists":
        return _pick(item,
                     //% "An item named %1 already exists."
                     qsTrId("lautta-err-exists"),
                     //% "An item with this name already exists."
                     qsTrId("lautta-err-exists-unnamed"))
    case "InvalidName":
        //% "This name can't be used here."
        return qsTrId("lautta-err-invalid-name")
    case "ReadOnlyFilesystem":
        return _pick(loc,
                     //% "%1 is read-only."
                     qsTrId("lautta-err-read-only"),
                     //% "This location is read-only."
                     qsTrId("lautta-err-read-only-unnamed"))
    case "DirectoryNotEmpty":
        //% "The folder isn't empty."
        return qsTrId("lautta-err-not-empty")
    case "TooManyConnections":
    case "RateLimited":
        return _pick(loc,
                     //% "%1 is busy. Try again in a moment."
                     qsTrId("lautta-err-busy"),
                     //% "The server is busy. Try again in a moment."
                     qsTrId("lautta-err-busy-unnamed"))
    case "Canceled":
        //% "Cancelled"
        return qsTrId("lautta-err-canceled")
    case "InvalidArgument":
        return _pick(item,
                     //% "Lautta can't do this with %1."
                     qsTrId("lautta-err-invalid-argument"),
                     //% "Lautta can't do this."
                     qsTrId("lautta-err-invalid-argument-unnamed"))
    case "ProtocolError":
        return _pick(item || loc,
                     //% "Lautta couldn't read %1."
                     qsTrId("lautta-err-unreadable"),
                     //% "Lautta couldn't read this."
                     qsTrId("lautta-err-unreadable-unnamed"))
    case "NotADirectory":
        return _pick(item,
                     //% "%1 isn't a folder."
                     qsTrId("lautta-err-not-a-folder"),
                     //% "This isn't a folder."
                     qsTrId("lautta-err-not-a-folder-unnamed"))
    case "IsADirectory":
        return _pick(item,
                     //% "%1 is a folder, not a file."
                     qsTrId("lautta-err-is-a-folder"),
                     //% "This is a folder, not a file."
                     qsTrId("lautta-err-is-a-folder-unnamed"))
    case "CrossesDevice":
        return _pick(item,
                     //% "%1 can't be moved there directly."
                     qsTrId("lautta-err-crosses-device"),
                     //% "This can't be moved there directly."
                     qsTrId("lautta-err-crosses-device-unnamed"))
    case "Io":
        return _pick(item || loc,
                     //% "Something went wrong while reading or writing %1."
                     qsTrId("lautta-err-io"),
                     //% "Something went wrong while reading or writing."
                     qsTrId("lautta-err-io-unnamed"))
    case "Internal":
        //% "Something went wrong inside Lautta."
        return qsTrId("lautta-err-internal")
    default:
        //% "Something went wrong."
        return qsTrId("lautta-err-generic")
    }
}

function _noSpace(loc, c) {
    if (c.needed !== undefined && c.free !== undefined) {
        if (loc)
            //% "Not enough space on %1 (needs %2, %3 free)."
            return Args.fill(qsTrId("lautta-err-no-space-sizes"), loc, _size(c.needed), _size(c.free))
        //% "Not enough space (needs %1, %2 free)."
        return Args.fill(qsTrId("lautta-err-no-space-sizes-unnamed"), _size(c.needed), _size(c.free))
    }
    return _pick(loc,
                 //% "Not enough space on %1."
                 qsTrId("lautta-err-no-space"),
                 //% "Not enough space."
                 qsTrId("lautta-err-no-space-unnamed"))
}

function actions(kind) {
    switch (kind) {
    case "AuthFailed": return ["updateSignIn"]
    case "ServerIdentityChanged": return ["reviewInSettings"]
    case "SecurityPolicy": return ["accountSettings"]
    case "NoSpace": return ["chooseAnotherFolder"]
    case "Locked": return ["retry"]
    case "ConnectionLost": return ["retryNow"]
    case "BridgeUnavailable": return ["retry"]
    default: return []
    }
}

function stopsPlayback(kind) {
    return kind !== "" && kind !== "PartlyPlayable"
}
