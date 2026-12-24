// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components/home"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: test
    property bool reachedEnd

    ViewerTools { id: tools }

    QtObject {
        id: servers

        property string cleared

        signal countChanged()

        function serverCleared(id) {
            return id === cleared
        }
    }

    function one(root, name) {
        var all = Find.named(root, name)
        return Check.that(all.length === 1, "one " + name + ": " + all.length) ? all[0] : null
    }

    function hintOf(warning) {
        var labels = Find.all(warning, function (x) { return x.wrapMode !== undefined && x.objectName === "" })
        return labels.length === 1 ? String(labels[0].text) : "<" + labels.length + " hint labels>"
    }

    function open(attention) {
        pageStack.push(pageComponent, { "attention": attention }, PageStackAction.Immediate)
        return pageStack.currentPage
    }

    function checkIdentity() {
        var page = open("server-identity-changed")
        var warning = one(page, "attentionWarning")
        if (!warning)
            return
        Check.that(warning.level === "security", "identity change is a security warning: " + warning.level)
        var icon = one(warning, "placeholderIcon")
        Check.that(icon && icon.visible && String(icon.source) === "image://theme/icon-l-attention",
               "identity change shows the attention icon")
        Check.that(icon && Qt.colorEqual(icon.color, Theme.errorColor), "its icon is in the error colour")
        var kicker = one(warning, "placeholderKicker")
        Check.that(kicker && kicker.visible, "identity change says security warning")
        var title = one(warning, "placeholderTitle")
        Check.that(title && title.text === qsTrId("lautta-attention-identity-title"), "identity title: " + (title && title.text))
        Check.that(title && Qt.colorEqual(title.color, Theme.errorColor) && title.opacity === 1.0,
               "identity title is in the error colour, full strength")
        var hint = hintOf(warning)
        Check.that(hint === qsTrId("lautta-err-identity-changed").arg("NAS") + "\n\n" + qsTrId("lautta-attention-identity-blocked"),
               "identity hint names the server, the risk and that Lautta won't connect: " + hint)
        var buttons = Find.named(warning, "placeholderButton")
        Check.that(buttons.length === 2, "two buttons: " + buttons.length)
        if (buttons.length === 2) {
            Check.that(buttons[0].text === qsTrId("lautta-attention-review"), "fix first: " + buttons[0].text)
            Check.that(buttons[1].text === qsTrId("lautta-attention-back"), "way out second: " + buttons[1].text)
            Check.that(!Qt.colorEqual(buttons[0].backgroundColor, buttons[1].backgroundColor), "the fix stands out")
        }
        page.act("account")
        Check.that(pageStack.currentPage === page && !pageStack.busy && pageStack.depth === 2,
               "review keeps the page; Settings opens over it")
        page.act("back")
        Check.waitFor(tools.pump, function () { return pageStack.currentPage !== page && !pageStack.busy }, "go back to leave the page")
    }

    function checkSignIn() {
        var page = open("auth-failed")
        var warning = one(page, "attentionWarning")
        if (!warning)
            return
        Check.that(warning.level === "warning", "sign-in failure is a plain warning: " + warning.level)
        var icon = one(warning, "placeholderIcon")
        Check.that(icon && icon.visible && Qt.colorEqual(icon.color, Theme.highlightColor),
               "sign-in failure shows the attention icon in the highlight colour")
        var kicker = one(warning, "placeholderKicker")
        Check.that(kicker && !kicker.visible, "sign-in failure is not called a security warning")
        var title = one(warning, "placeholderTitle")
        Check.that(title && title.text === qsTrId("lautta-attention-auth-title"), "sign-in title: " + (title && title.text))
        Check.that(title && Qt.colorEqual(title.color, Theme.highlightColor), "sign-in title is in the highlight colour")
        Check.that(hintOf(warning) === qsTrId("lautta-err-auth-failed").arg("NAS"), "sign-in hint names the server: " + hintOf(warning))
        var buttons = Find.named(warning, "placeholderButton")
        Check.that(buttons.length === 2 && buttons[0].text === qsTrId("lautta-attention-update")
               && buttons[1].text === qsTrId("lautta-viewers-retry"), "update sign-in, or try again")
        page.act("retry")
        waitForFolder("try again opens the folder")
    }

    function waitForFolder(what) {
        Check.waitFor(tools.pump, function () { return pageStack.currentPage.uri === "lautta://nv-account:1/Photos" && !pageStack.busy }, what)
        Check.that(pageStack.depth === 2, what + " in place of the warning")
        pageStack.pop(null, PageStackAction.Immediate)
    }

    function checkMarkGone() {
        servers.cleared = ""
        var page = open("auth-failed")
        servers.countChanged()
        servers.cleared = "nv-account:2"
        servers.countChanged()
        Check.that(pageStack.currentPage === page, "the warning stays while the server is marked")
        servers.cleared = "nv-account:1"
        servers.countChanged()
        waitForFolder("a new password opens the folder")
    }

    Component.onCompleted: {
        if (pageStack.depth === 0)
            pageStack.push(blank, {}, PageStackAction.Immediate)
        checkIdentity()
        checkSignIn()
        checkMarkGone()
        reachedEnd = true
    }

    Component {
        id: blank

        Page { }
    }

    Component {
        id: pageComponent

        ServerAttentionPage {
            locationId: "nv-account:1"
            serverName: "NAS"
            folderUri: "lautta://nv-account:1/Photos"
            locations: servers
        }
    }
}
