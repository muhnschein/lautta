// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/search/SearchGroups.js" as SearchGroups
import "../check.js" as Check

QtObject {
    property bool reachedEnd
    function group(state, extra) {
        var g = { "key": "nv-nas", "name": "NAS", "kind": "server", "state": state, "folders": 0, "hits": 0,
                  "errors": 0, "errorKind": "" }
        for (var k in extra)
            g[k] = extra[k]
        return g
    }

    Component.onCompleted: {
        var groups = [group("done", { "key": "@device", "kind": "device", "name": "" }), group("searching")]
        Check.same(SearchGroups.name(groups[0]), "lautta-search-group-device", "the device has its own name")
        Check.same(SearchGroups.name(groups[1]), "NAS", "a server keeps its name")
        Check.same(SearchGroups.name(null), "", "no group, no name")

        Check.same(SearchGroups.status(group("searching")), "lautta-search-group-searching", "searching, nothing walked yet")
        Check.same(SearchGroups.status(group("searching", { "folders": 25 })), "lautta-search-group-searching-folders",
             "searching with a folder count")
        Check.same(SearchGroups.status(group("stopped")), "lautta-search-group-stopped", "stopped")
        Check.same(SearchGroups.status(group("done", { "hits": 3 })), "lautta-search-group-found", "found some")
        Check.same(SearchGroups.status(group("done")), "lautta-search-group-none", "found nothing")
        Check.same(SearchGroups.status(group("done", { "hits": 2000, "limited": true })), "lautta-search-group-first",
             "a cut list says it shows the first results")
        Check.same(SearchGroups.limited([group("done"), group("done", { "limited": true })]), true, "one cut group is enough")
        Check.same(SearchGroups.limited([group("done", { "limited": false }), group("searching")]), false, "nothing cut")
        Check.same(["TimedOut", "NetworkUnreachable", "ConnectionLost", "BridgeUnavailable", "TooManyConnections",
              "RateLimited", "LocationGone"].map(function (k) {
                  return SearchGroups.status(group("failed", { "errorKind": k }))
              }),
             ["lautta-search-group-unreachable", "lautta-search-group-unreachable", "lautta-search-group-unreachable",
              "lautta-search-group-unreachable", "lautta-search-group-unreachable", "lautta-search-group-unreachable",
              "lautta-search-group-unreachable"], "connection failures read as not reachable")
        Check.same(SearchGroups.status(group("failed", { "errorKind": "PermissionDenied" })), "lautta-search-group-denied",
             "access refused")
        Check.same(["AuthFailed", "ServerIdentityUnknown", "ServerIdentityChanged", "PasswordRequired", "SecurityPolicy"]
             .map(function (k) { return SearchGroups.status(group("failed", { "errorKind": k })) }),
             ["lautta-search-group-attention", "lautta-search-group-attention", "lautta-search-group-attention",
              "lautta-search-group-attention", "lautta-search-group-attention"], "sign-in trouble needs attention")
        Check.same(SearchGroups.status(group("failed", { "errorKind": "Io" })), "lautta-search-failed", "anything else failed")
        Check.same(SearchGroups.status(null), "", "no group, no status")
        Check.same([SearchGroups.failed(group("failed")), SearchGroups.failed(group("done")), SearchGroups.failed(null)],
             [true, false, false], "only a failed group is failed")

        var locations = [{ "value": "location:vol-sd", "label": "SD card", "kind": "volume",
                           "icon": "image://theme/icon-m-sd-card" },
                         { "value": "location:nv-nas", "label": "NAS", "kind": "server", "icon": "server" }]
        var all = SearchGroups.scopeChoices(true, "Uni", locations)
        Check.same(all.map(function (c) { return c.value }),
             ["folder", "device", "location:vol-sd", "location:nv-nas", "everywhere"],
             "folder, device, each volume and server, then everywhere")
        Check.same(all.map(function (c) { return c.label }),
             ["Uni", "lautta-search-group-device", "SD card", "NAS", "lautta-search-scope-everywhere"], "their names")
        Check.same(["folder", "device", "location:vol-sd", "location:nv-nas", "everywhere", "location:gone"]
             .map(function (s) { return SearchGroups.scopeIcon(s, all) }),
             ["image://theme/icon-m-folder", "image://theme/icon-m-device", "image://theme/icon-m-sd-card", "server",
              "image://theme/icon-m-website", "image://theme/icon-m-folder"], "an icon per scope")
        Check.same([SearchGroups.hasChoice(all, "location:nv-nas"), SearchGroups.hasChoice(all, "location:gone"),
              SearchGroups.hasChoice([], "device")], [true, false, false], "a scope is among the choices or not")
        Check.same(SearchGroups.scopeChoices(false, "", [locations[0]]).map(function (c) { return c.value }),
             ["device", "location:vol-sd", "everywhere"], "no folder from Home; a card alone makes everywhere")
        Check.same(SearchGroups.scopeChoices(false, "", []).map(function (c) { return c.value }),
             ["device"], "the phone alone: no everywhere")

        var choices = [{ "value": "", "label": "Any type" }, { "value": "image", "label": "Images" }]
        Check.same(SearchGroups.labelOf(choices, "image"), "Images", "a choice's label")
        Check.same(SearchGroups.labelOf(choices, ""), "Any type", "the empty value has a label too")
        Check.same(SearchGroups.labelOf(choices, "video"), "", "an unknown value has none")
        reachedEnd = true
    }
}
