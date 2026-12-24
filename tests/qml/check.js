// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library
.import "wait.js" as Wait

function that(ok, what) {
    if (!ok)
        console.error("FAILED: " + what)
    return ok
}

function same(got, want, what) {
    var g = JSON.stringify(got)
    var w = JSON.stringify(want)
    return that(g === w, what + ": " + g + ", not " + w)
}

function waitFor(pump, done, what) {
    return that(Wait.until(pump, done), "timed out waiting for " + (typeof what === "function" ? what() : what))
}
