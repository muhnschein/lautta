// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

function until(pump, done, seconds) {
    var end = Date.now() + 1000 * (seconds || 30)
    for (;;) {
        if (done())
            return true
        if (Date.now() >= end)
            return false
        pump(20)
    }
}

function untilOnASlowMachine(pump, done, seconds) {
    return until(function () {
        var free = Date.now() + 60
        while (Date.now() < free) { }
        pump(1)
    }, done, seconds)
}
