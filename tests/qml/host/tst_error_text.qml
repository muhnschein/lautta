// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/ErrorText.js" as ErrorText

Item {
    property bool reachedEnd

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    Component.onCompleted: {
        var named = ErrorText.message("TooMuchMemory", { "item": "big.xz", "location": "Documents" })
        check(named === "lautta-err-too-much-memory", "names the file and says why: " + named)
        var unnamed = ErrorText.message("TooMuchMemory", {})
        check(unnamed === "lautta-err-too-much-memory-unnamed", "says why without a name: " + unnamed)
        var packed = ErrorText.message("UnknownPacking", { "item": "a.txt", "location": "Documents" })
        check(packed === "lautta-err-unknown-packing", "names the file, not the folder it goes to: " + packed)
        packed = ErrorText.message("UnknownPacking", { "location": "Documents" })
        check(packed === "lautta-err-unknown-packing-unnamed", "never blames the folder it goes to: " + packed)
        var server = { "location": "NAS", "open": true, "relists": true }
        var back = ErrorText.message("TimedOut", server)
        check(back === "lautta-dir-err-unreachable-hint", "server folder that timed out says it opens by itself: " + back)
        back = ErrorText.message("NetworkUnreachable", server)
        check(back === "lautta-dir-err-unreachable-hint", "server folder without network says it opens by itself: " + back)
        back = ErrorText.message("ConnectionLost", server)
        check(back === "lautta-dir-err-unreachable-hint", "server folder whose connection dropped says it opens by itself: " + back)
        back = ErrorText.message("TimedOut", { "open": true, "relists": true })
        check(back === "lautta-dir-err-unreachable-hint-unnamed", "unnamed server says it opens by itself: " + back)
        var plain = ErrorText.message("TimedOut", { "location": "NAS", "open": true })
        check(plain === "lautta-err-unreachable", "elsewhere it only says the place is out of reach: " + plain)
        var gone = ErrorText.message("LocationGone", server)
        check(gone === "lautta-err-location-gone", "a removed server never promises to come back: " + gone)
        var bridge = ErrorText.message("BridgeUnavailable", server)
        check(bridge === "lautta-err-bridge-gone", "stopped network service never promises to come back: " + bridge)
        var part = ErrorText.message("PartlyPlayable", { "item": "a.mkv", "location": "NAS", "open": true })
        check(part === "lautta-err-partly-playable", "a missing decoder blames neither the sound nor the picture: " + part)
        check(!ErrorText.stopsPlayback("PartlyPlayable"), "the rest plays on")
        var drive = ErrorText.message("DriveUnreadable", { "location": "STICK" })
        check(drive === "lautta-err-drive-unreadable", "a drive the phone cannot read is not a place that can't do this: " + drive)
        reachedEnd = true
    }
}
