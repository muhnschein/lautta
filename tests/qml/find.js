// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

function all(item, pred, out, seen) {
    out = out || []
    seen = seen || []
    if (!item || seen.indexOf(item) >= 0)
        return out
    seen.push(item)
    if (pred(item))
        out.push(item)
    var kids = item.children || []
    for (var i = 0; i < kids.length; ++i)
        all(kids[i], pred, out, seen)
    if (item.contentItem)
        all(item.contentItem, pred, out, seen)
    return out
}

function named(root, name) {
    return all(root, function (x) { return x.objectName === name })
}

function lists(root) {
    return all(root, function (x) { return x.forceLayout !== undefined && x.cacheBuffer !== undefined })
}

function pulleys(root) {
    return all(root, function (x) { return x._isPullDownMenu === true })
}
