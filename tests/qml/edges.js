// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

function problem(tiles, page, columns, margin) {
    var left = page.width
    var right = 0
    for (var i = 0; i < tiles.length; ++i) {
        var x = tiles[i].mapToItem(page, 0, 0).x
        left = Math.min(left, x)
        right = Math.max(right, x + tiles[i].width)
    }
    var room = page.width - right
    if (Math.abs(left - margin) > 0.5 || room < margin - 0.5 || room > margin + columns)
        return tiles.length + " tiles keep " + left + " left and " + room + " right of " + page.width + ", not " + margin
    return ""
}
