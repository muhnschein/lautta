// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

var ELLIPSIS = "…"

function escaped(s) {
    return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
}

function ranges(json) {
    try {
        var list = JSON.parse(json || "[]")
        return list instanceof Array ? list : []
    } catch (e) {
        return []
    }
}

function ranged(text, marks, color, offset) {
    var shift = offset || 0
    var out = ""
    var done = 0
    for (var i = 0; marks && i < marks.length; ++i) {
        var start = Math.max(marks[i][0] - shift, done)
        var end = Math.min(marks[i][0] + marks[i][1] - shift, text.length)
        if (end <= start)
            continue
        out += escaped(text.substring(done, start))
            + "<b><font color=\"" + color + "\">" + escaped(text.substring(start, end)) + "</font></b>"
        done = end
    }
    return done > 0 ? out + escaped(text.substring(done)) : ""
}

function _part(text, marks, color, at) {
    return (at >= 0 && ranged(text, marks, color, at)) || escaped(text)
}

function rangedLines(name, lines, marks, color) {
    if (!marks || marks.length === 0)
        return ""
    var from = 0
    var out = []
    for (var i = 0; i < lines.length; ++i) {
        var line = lines[i]
        var at = name.indexOf(line, from)
        var cut = line.indexOf(ELLIPSIS)
        if (at >= 0 || cut < 0) {
            out.push(_part(line, marks, color, at))
            from = at >= 0 ? at + line.length : from
            continue
        }
        var head = line.slice(0, cut)
        var tail = line.slice(cut + 1)
        var tailAt = name.length - tail.length
        out.push(_part(head, marks, color, name.indexOf(head, from)) + ELLIPSIS
                 + _part(tail, marks, color, name.slice(tailAt) === tail ? tailAt : -1))
    }
    return out.join("<br>")
}
