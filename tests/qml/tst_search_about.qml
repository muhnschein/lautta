// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "check.js" as Check

ApplicationWindow {
    id: test
    property bool reachedEnd

    function walk(item, out) {
        out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            walk(kids[i], out)
        if (item.contentItem && item.contentItem !== item)
            walk(item.contentItem, out)
        return out
    }

    function check(page) {
        var items = walk(page, [])
        var named = function (name) {
            return items.filter(function (x) { return x.objectName === name })[0]
        }
        var icon = named("aboutIcon")
        Check.that(icon && String(icon.source).indexOf("image://lautta-icon/") === 0
               && String(icon.source).indexOf("/icons/lautta.svg?") > 0 && icon.status === Image.Ready,
               "Lautta's glyph: " + (icon ? icon.source + " " + icon.status : "none"))
        Check.that(icon && Qt.colorEqual(icon.color, Theme.highlightColor), "in the ambience colour: " + (icon ? icon.color : "none"))
        var texts = items.filter(function (x) { return typeof x.text === "string" && x.visible })
                         .map(function (x) { return x.text })
        Check.that(texts.indexOf(qsTrId("lautta-about-tagline")) >= 0, "the claim: " + JSON.stringify(texts))
        Check.that(named("accessHint") === undefined, "no hint to change access")
        Check.that(texts.indexOf(qsTrId("lautta-about-permissions")) < 0 && texts.indexOf("Permissions") < 0,
               "no Permissions section: " + JSON.stringify(texts))
        return named
    }

    function labels(page) {
        return walk(page, []).filter(function (x) { return typeof x.label === "string" && typeof x.value === "string" && x.visible })
                             .map(function (x) { return x.label })
                             .filter(function (label, i, all) { return all.indexOf(label) === i })
    }

    function copiedByReport(page) {
        Clipboard.text = ""
        page.reportProblem()
        return Clipboard.text
    }

    function checkWithoutNetvfs(page) {
        var named = check(page)
        var entries = [qsTrId("lautta-about-source-licence"), qsTrId("lautta-about-report")]
        Check.that(named("appVersion").text === qsTrId("lautta-app-name") + " " + App.version && /\d/.test(App.version),
               "app and version on one line: " + named("appVersion").text)
        Check.that(!named("netvfsVersion").visible, "no netvfs line without netvfs: " + named("netvfsVersion").text)
        Check.that(JSON.stringify(labels(page)) === JSON.stringify(entries), "only the two entries: " + JSON.stringify(labels(page)))
        Check.that(/^Sailfish OS \d/.test(App.osName()), "the system's name and version: " + App.osName())
        var copied = copiedByReport(page)
        Check.that(copied === named("appVersion").text + "\n" + App.osName(), "a report without netvfs: " + copied)

        page.bridgeVersion = "2.0.2"
        Check.that(!named("netvfsVersion").visible, "no netvfs line once netvfs is gone: " + named("netvfsVersion").text)
    }

    function checkWithNetvfs(page) {
        var named = check(page)
        var want = [qsTrId("lautta-about-status"), qsTrId("lautta-about-source-licence"), qsTrId("lautta-about-report")]
        page.bridgeVersion = ""
        page.bridgeStatus = "connecting"
        Check.that(!named("netvfsVersion").visible, "no netvfs line before its version is known")
        page.bridgeVersion = "2.0.2"
        page.bridgeStatus = "ready"
        Check.that(named("netvfsVersion").visible && named("netvfsVersion").text === "netvfs 2.0.2",
               "netvfs and its version: " + named("netvfsVersion").text)
        Check.that(JSON.stringify(labels(page)) === JSON.stringify(want), "status, no access, then the entries: " + JSON.stringify(labels(page)))
        Clipboard.text = ""
        named("reportEntry").clicked(null)
        Check.that(Clipboard.text === named("appVersion").text + "\nnetvfs 2.0.2\n" + App.osName(),
               "a report names all versions: " + Clipboard.text)
    }

    initialPage: Component {
        AboutPage {
            onStatusChanged: {
                if (status === PageStatus.Active && !test.reachedEnd) {
                    test.checkWithoutNetvfs(this)
                    test.checkWithNetvfs(this)
                    test.reachedEnd = true
                }
            }
        }
    }
}
