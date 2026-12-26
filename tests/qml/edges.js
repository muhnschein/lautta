// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

function problem(tiles, names, page, padding) {
    var columns = {}
    tiles.forEach(function (tile) { columns[Math.round(tile.mapToItem(page, 0, 0).x)] = tile })
    var row = Object.keys(columns).map(Number).sort(function (a, b) { return a - b }).map(function (x) { return columns[x] })
    var end = 0
    var spaces = row.map(function (tile) {
        var x = tile.mapToItem(page, 0, 0).x
        var space = x - end
        end = x + tile.width
        return space
    }).concat(page.width - end)
    var wanted = spaces.map(function (_, n) { return n === 0 || n === row.length ? 0 : 2 * padding })
    var fine = row.length > 1 && spaces.every(function (space, n) { return Math.abs(space - wanted[n]) < 0.1 })
    if (!fine)
        return "spaces beside the tiles " + spaces + ", not " + wanted
    var sizes = tiles.map(function (tile) { return [tile.mapToItem(page, 0, 0).x, tile.width, tile.height, tile.size] })
    if (!sizes.every(function (size) { return size.every(function (px) { return px === Math.round(px) }) && size[2] === sizes[0][2] && size[3] === size[2] }))
        return "tiles off whole pixels, of uneven height or asking for uneven pictures " + JSON.stringify(sizes)
    var text = names.reduce(function (least, name) {
        var x = name.mapToItem(page, 0, 0).x
        return Math.min(least, x, page.width - x - name.width)
    }, page.width)
    return Math.abs(text - padding / 2) < 0.1 ? "" : "names keep " + text + " to the screen's edge, not " + padding / 2
}

function problemAtWidths(tiles, names, page, padding) {
    var found = problem(tiles, names, page, padding)
    for (var wider = 1; wider < 3 && found === ""; ++wider) {
        page.width += 1
        found = problem(tiles, names, page, padding)
    }
    page.width -= wider - 1
    return found
}

function jumps(cells) {
    var seen = []
    cells.forEach(function (cell) {
        var width = cell.width
        cell.widthChanged.connect(function () {
            if (Math.abs(cell.width - width) > 1)
                seen.push(width + " to " + cell.width)
        })
    })
    return seen
}

function overhang(icon) {
    var most = 0
    for (var i = 0; i < icon.children.length; ++i) {
        var c = icon.children[i]
        if (c.visible)
            most = Math.max(most, -c.x, -c.y, c.x + c.width - icon.width, c.y + c.height - icon.height)
    }
    return most
}
