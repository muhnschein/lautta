// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

var connectionKinds = ["NetworkUnreachable", "ConnectionLost", "TimedOut"]

function pick(state) {
    if (state.offline)
        return "offline"
    if (state.failed)
        return "error"
    if (state.large && state.loading)
        return "large"
    if (state.restricted)
        return "access"
    if (state.large)
        return "large"
    return state.suggestGrid ? "grid" : ""
}

function covers(shown, shownKind, kind) {
    if (shown === "offline")
        return connectionKinds.indexOf(kind) >= 0
    return shown === "error" && shownKind === kind
}
