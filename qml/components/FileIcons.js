// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

function kind(category, isDir) {
    if (isDir)
        return "folder"
    switch (category) {
    case "folder":
    case "image":
    case "video":
    case "audio":
    case "archive":
    case "package":
    case "database":
    case "text":
    case "code":
    case "markdown":
    case "pdf":
    case "document":
    case "spreadsheet":
    case "presentation":
    case "mail":
    case "calendar":
    case "contact":
    case "notebook":
    case "key":
    case "executable":
    case "font":
    case "disk":
    case "cad":
        return category
    }
    return "file"
}

function setFor(px) {
    var side = Math.round(px)
    if (side % 28 === 0)
        return 28
    if (side % 32 === 0)
        return 32
    if (side % 80 === 0)
        return 80
    return 28
}

function snap(px) {
    return Math.max(28, Math.round(px / 28) * 28)
}

function sized(icon, px) {
    return icon.indexOf("file-") === 0 ? icon + "-" + setFor(px) : icon
}

function glyph(category, isDir, px) {
    return sized("file-" + kind(category, isDir), px)
}

function source(name, pixelRatio) {
    if (name.length === 0 || name.indexOf(":") >= 0)
        return name
    var path = Qt.resolvedUrl("../icons/" + name + ".svg").toString().replace(/^file:\/\//, "")
    return "image://lautta-icon" + path + "?stroke=" + 2 * pixelRatio
}

var asked = {}
var askedBefore = {}
var askedCount = 0

function request(source, width, height) {
    if (width < 1 || height < 1)
        return { "width": 0, "height": 0 }
    var path = source.replace(/#.*$/, "")
    var wish = source.slice(path.length) + " " + width + "x" + height
    var taken = asked[path] || askedBefore[path] || { "1": "video poster" }
    if (asked[path] === undefined && ++askedCount > 4000) {
        askedBefore = asked
        asked = {}
        askedCount = 1
    }
    asked[path] = taken
    for (var extra = width === height ? 0 : 1; extra <= height / 4; ++extra) {
        var key = width ^ (height + extra)
        if (taken[key] === undefined)
            taken[key] = wish
        if (taken[key] === wish)
            return { "width": width, "height": height + extra }
    }
    asked[path] = { "1": "video poster" }
    asked[path][width ^ height] = wish
    return { "width": width, "height": height }
}

function whole(px) {
    return Math.ceil(px - 0.001)
}

var pageSizes = {}
var pageSizeCount = 0

function pageSize(key, width, height) {
    if (width > 0 && height > 0) {
        if (pageSizes[key] === undefined && ++pageSizeCount > 2000) {
            pageSizes = {}
            pageSizeCount = 1
        }
        pageSizes[key] = { "width": width, "height": height }
    }
    return pageSizes[key] || { "width": 0, "height": 0 }
}
