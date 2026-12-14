// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library
.import "../Args.js" as Args

function problem(name) {
    switch (name) {
    case "encrypted":
        //% "This PDF is protected with a password."
        return qsTrId("lautta-viewers-pdf-encrypted")
    case "empty":
        //% "This PDF has no pages."
        return qsTrId("lautta-viewers-pdf-empty")
    case "tooLarge":
        //% "This PDF is too large to show here."
        return qsTrId("lautta-viewers-pdf-too-large")
    default:
        //% "This file can't be read as a PDF."
        return qsTrId("lautta-viewers-pdf-invalid")
    }
}

function hit(current, count, page) {
    //% "%1 of %2 · page %3"
    return Args.fill(qsTrId("lautta-viewers-pdf-hit"), current, count, page)
}

function notFound(pages) {
    //% "Not found in %n pages"
    return qsTrId("lautta-viewers-pdf-not-found", pages)
}

function isWebLink(url) {
    var parts = /^https?:\/\/([^\/?#\s]*)\S*$/i.exec(url)
    return parts !== null && parts[1] !== "" && parts[1].indexOf("@") < 0
            && !/[\u0000-\u001f\u007f-\u009f\u00ad\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff]/.test(url)
}

function currentItem(outline, page) {
    var found = -1
    var best = -1
    for (var i = 0; i < outline.length; ++i) {
        var p = outline[i].page
        if (p >= 0 && p >= best && p <= page) {
            found = i
            best = p
        }
    }
    return found
}

function typedPage(text, pages) {
    if (!/^\s*\d+\s*$/.test(text))
        return -1
    var n = parseInt(text, 10)
    return n >= 1 && n <= pages ? n - 1 : -1
}
