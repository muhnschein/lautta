// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

function fill(text) {
    var args = arguments
    return text.replace(/%(\d\d?)/g, function (placeholder, number) {
        var i = parseInt(number, 10)
        return i >= 1 && args[i] !== undefined ? String(args[i]) : placeholder
    })
}
