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
