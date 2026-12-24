// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: win
    property bool reachedEnd

    function texts(buttons) {
        return buttons.map(function (b) { return b.text + (b.primary ? "*" : "") + ":" + b.action }).join(", ")
    }

    function check(view) {
        var name = view.model.locationName
        Check.that(view.placeholderTitle("error", "ServerIdentityChanged") === qsTrId("lautta-attention-identity-title"),
               "identity title as on the attention page")
        Check.that(view.placeholderTitle("error", "AuthFailed") === qsTrId("lautta-attention-auth-title"),
               "sign-in title as on the attention page")
        Check.that(view.placeholderHint("error", "ServerIdentityChanged")
               === qsTrId("lautta-err-identity-changed").arg(name) + "\n\n" + qsTrId("lautta-attention-identity-blocked"),
               "identity hint as on the attention page: " + view.placeholderHint("error", "ServerIdentityChanged"))

        var want = qsTrId("lautta-attention-review") + "*:account, " + qsTrId("lautta-dir-details") + ":details"
        var got = texts(view.placeholderButtons("error", "ServerIdentityChanged"))
        Check.that(got === want, "identity change: review first, no retry: " + got)
        want = qsTrId("lautta-attention-update") + "*:account, " + qsTrId("lautta-dir-details") + ":details"
        got = texts(view.placeholderButtons("error", "AuthFailed"))
        Check.that(got === want, "sign-in failure: update first: " + got)
        want = qsTrId("lautta-dir-retry") + ":retry, " + qsTrId("lautta-attention-server-settings") + ":account, "
               + qsTrId("lautta-dir-details") + ":details"
        got = texts(view.placeholderButtons("error", "ServerIdentityUnknown"))
        Check.that(got === want, "certificate that cannot be trusted: retry, then the server's settings: " + got)
        want = qsTrId("lautta-dir-retry") + ":retry, " + qsTrId("lautta-dir-details") + ":details"
        got = texts(view.placeholderButtons("error", "NotFound"))
        Check.that(got === want, "other errors keep retry: " + got)
    }

    Component.onCompleted: {
        pageStack.push(pageComponent, { "uri": "lautta://user-documents/" }, PageStackAction.Immediate)
        var views = Find.all(pageStack.currentPage, function (x) { return x.placeholderButtons !== undefined })
        if (Check.that(views.length === 1, "one folder view: " + views.length))
            check(views[0])
        reachedEnd = true
    }

    Component {
        id: pageComponent

        DirectoryPage { }
    }
}
