pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls as QQC
import QtQuick.Layouts
import org.kde.kirigami as Kirigami
import "Pace.js" as Pace

Rectangle {
    id: view
    required property var report
    required property bool loading
    required property bool failed
    required property int now
    required property string credit
    required property string reviews
    readonly property var cache: report && report.cache
    readonly property string syncState: report && report.sync || "pending"
    readonly property var grantPace: Pace.grantPace(credit, now * 1000)
    signal refresh()
    signal selectRoute(string mode)
    property string pendingRoute: ""
    property bool routeFailed: false
    property string filter: "All"
    property bool recent: false
    readonly property var tabs: ["All", "Claude", "OpenAI"]
    property PaceColors colors: PaceColors {}
    readonly property color soft: colors.soft
    readonly property color blue: colors.blue
    readonly property color peach: colors.peach
    readonly property color mint: colors.mint
    readonly property color warning: colors.negative
    color: colors.surface
    radius: 12
    implicitWidth: 468
    // Measure the tallest page, not the selected one. Plasma anchors the popup
    // to the panel, so changing height would move the tabs under the pointer.
    implicitHeight: 164 + pages.implicitHeight

    function date(seconds) { return Qt.formatDateTime(new Date(Math.round(seconds/60)*60000), "ddd d MMM  ·  hh:mm") }
    function details(a) {
        const parts = []
        const session = a.limits.session
        if (a.remaining > 0 && session && session.reset > now)
            parts.push("5h  " + (100-session.used).toFixed(0) + "% left until " +
                       Qt.formatDateTime(new Date(Math.round(session.reset/60)*60000),"hh:mm"))
        for (const model in a.limits.scoped) {
            const bucket = a.limits.scoped[model]
            if (bucket.reset > now && bucket.used > 0) parts.push(model + "  " + (100-bucket.used).toFixed(0) + "% left")
        }
        return parts.join("     ·     ")
    }

    component Label: Text {
        color: view.colors.text; font.pixelSize: 13; textFormat: Text.PlainText
        elide: Text.ElideRight
    }
    component Caption: Label { color: view.soft; font.pixelSize: 12 }
    component Action: QQC.AbstractButton {
        id: action
        property string iconName
        property string hint
        implicitWidth: 30; implicitHeight: 30
        QQC.ToolTip.text: hint
        QQC.ToolTip.visible: hovered
        background: Rectangle { radius: 6; color: action.hovered || action.visualFocus ? view.colors.line : "transparent" }
        contentItem: Item {
            Kirigami.Icon {
                anchors.centerIn: parent
                width: 17; height: 17
                source: action.iconName; color: view.soft; isMask: true
            }
        }
        Accessible.name: hint
    }
    ColumnLayout {
        anchors.fill: parent
        anchors.margins: 18
        spacing: 12
        RowLayout {
            Layout.fillWidth: true
            spacing: 3
            Rectangle {
                implicitWidth: 227; implicitHeight: 34; color: view.colors.dark ? "#0d151e" : "#e6edf3"; radius: 9
                RowLayout {
                    anchors.fill: parent; anchors.margins: 3; spacing: 1
                    Repeater {
                        model: view.tabs
                        QQC.AbstractButton {
                            id: tab
                            required property string modelData
                            Layout.fillWidth: true; Layout.preferredWidth: modelData === "All" ? 52 : 80
                            Layout.fillHeight: true
                            checked: view.filter === modelData
                            text: modelData
                            onClicked: view.filter = modelData
                            background: Rectangle {
                                radius: 6; color: tab.checked ? (view.colors.dark ? "#354555" : "#ffffff")
                                    : tab.hovered ? view.colors.line : "transparent"
                                border.color: tab.visualFocus ? view.mint : "transparent"
                            }
                            contentItem: Label {
                                text: tab.text
                                horizontalAlignment: Text.AlignHCenter; verticalAlignment: Text.AlignVCenter
                                color: tab.text === "OpenAI" ? view.blue : tab.text === "Claude" ? view.peach
                                    : tab.checked ? view.colors.text : view.soft
                                font.weight: Font.DemiBold
                            }
                        }
                    }
                }
            }
            Item { Layout.fillWidth: true }
            Caption {
                text: view.loading ? "Updating" : view.report ? Qt.formatDateTime(new Date(view.report.checked*1000),"hh:mm") : ""
            }
            Action {
                iconName: "view-refresh"; hint: "Refresh usage"; enabled: !view.loading && !view.pendingRoute
                onClicked: view.refresh()
            }
            Action {
                iconName: "window-new"; hint: "Open CLIProxy"
                onClicked: Qt.openUrlExternally("http://localhost/cliproxy/")
            }
        }
        RowLayout {
            Layout.fillWidth: true; spacing: 10
            Caption {
                text: view.routeFailed ? "Retry" : view.pendingRoute ? "Saving…" : "Claude"
                color: view.routeFailed ? view.warning : view.peach
                font.weight: Font.DemiBold
                Layout.preferredWidth: 49
            }
            Rectangle {
                Layout.fillWidth: true; implicitHeight: 34; radius: 9
                color: view.colors.dark ? "#0d151e" : "#e6edf3"
                RowLayout {
                    anchors.fill: parent; anchors.margins: 3; spacing: 1
                    Repeater {
                        model: Pace.routes
                        QQC.AbstractButton {
                            id: choice
                            required property var modelData
                            Layout.fillWidth: true; Layout.preferredWidth: label.implicitWidth + 18
                            Layout.fillHeight: true
                            enabled: !!view.report && !view.loading && !view.pendingRoute
                            checked: !!view.report && view.report.routing === modelData.id
                            text: modelData.label
                            Accessible.name: "Claude routing: " + text
                            QQC.ToolTip.visible: hovered
                            QQC.ToolTip.delay: 350
                            QQC.ToolTip.text: modelData.hint + "\nExisting sessions keep their ready account."
                            onClicked: if (!checked || view.routeFailed) view.selectRoute(modelData.id)
                            background: Rectangle {
                                radius: 6
                                color: choice.checked ? Qt.alpha(view.peach, 0.16)
                                    : choice.hovered ? view.colors.line : "transparent"
                                border.color: choice.visualFocus ? view.peach : "transparent"
                            }
                            contentItem: Label {
                                id: label
                                text: choice.text; font.pixelSize: 12; font.weight: Font.DemiBold
                                horizontalAlignment: Text.AlignHCenter; verticalAlignment: Text.AlignVCenter
                                color: choice.checked ? view.peach : view.soft
                            }
                        }
                    }
                }
            }
        }
        RowLayout {
            Layout.fillWidth: true
            spacing: 6
            Caption { text: "New chats" }
            Label {
                text: view.failed ? "Unknown" : Pace.preference(view.report, view.now)
                Layout.fillWidth: true; font.weight: Font.DemiBold; color: view.peach
            }
            QQC.AbstractButton {
                id: sync
                enabled: !!view.report && !view.loading && !view.pendingRoute
                implicitHeight: 24; implicitWidth: syncLabel.implicitWidth + 18
                text: ({"connected":"Sync on", "offline":"Peer offline", "peer-off":"Peer off",
                        "pending":"Sync pending", "off":"Sync off"})[view.syncState] || "Sync unknown"
                Accessible.name: "Share Claude routing with the other workstation: " + text
                onClicked: view.selectRoute("sync")
                QQC.ToolTip.visible: hovered
                QQC.ToolTip.text: (view.syncState === "off" ? "Enable" : "Disable") +
                    " sharing the routing mode between main and laptop.\nLatest choice wins on reconnect. Logins stay local."
                background: Rectangle {
                    radius: 6; color: Qt.alpha(syncLabel.color, sync.hovered ? 0.18 : 0.09)
                    border.color: sync.visualFocus ? view.mint : "transparent"
                }
                contentItem: Caption {
                    id: syncLabel
                    horizontalAlignment: Text.AlignHCenter; verticalAlignment: Text.AlignVCenter
                    color: view.syncState === "connected" ? view.mint : view.soft
                    text: sync.text
                }
            }
        }
        StackLayout {
            id: pages
            currentIndex: view.tabs.indexOf(view.filter)
            Layout.fillWidth: true; Layout.fillHeight: true
            Repeater {
                model: view.tabs
                Page { }
            }
        }
    }

    component Page: Item {
            id: page
            required property string modelData
            readonly property var stats: view.failed ? { error: "Usage refresh failed" }
                : Pace.summary(view.report, modelData, view.now, view.recent)
            implicitHeight: stats.error ? 86 : body.implicitHeight
            Label {
                anchors.fill: parent
                horizontalAlignment: Text.AlignHCenter; verticalAlignment: Text.AlignVCenter
                text: page.stats.error || ""
            }
            ColumnLayout {
                id: body
                visible: !page.stats.error
                anchors.fill: parent; spacing: 8
                Label { text: "Weekly remaining by provider"; font.weight: Font.DemiBold; font.pixelSize: 15 }
                RowLayout {
                    Layout.fillWidth: true
                    spacing: 8
                    Repeater {
                        model: page.stats.pools || []
                        Rectangle {
                            id: card
                            required property var modelData
                            readonly property color tint: modelData.provider === "Claude" ? view.peach : view.blue
                            Layout.fillWidth: true; Layout.preferredWidth: 1
                            implicitHeight: 99; radius: 9
                            color: Qt.alpha(tint, 0.075)
                            ColumnLayout {
                                anchors.fill: parent; anchors.margins: 10
                                spacing: 3
                                RowLayout {
                                    Layout.fillWidth: true
                                    Label { text: card.modelData.provider; color: card.tint; font.weight: Font.DemiBold }
                                    Item { Layout.fillWidth: true }
                                    Caption { text: (Math.floor(card.modelData.safe*10)/10).toFixed(1) + "% / day" }
                                }
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 8
                                    Label {
                                        text: card.modelData.remaining.toFixed(1) + "%"
                                        font.pixelSize: 29; font.weight: Font.DemiBold; font.letterSpacing: -0.8
                                    }
                                    Label {
                                        text: Pace.signed(card.modelData.delta)
                                        font.pixelSize: 18; font.weight: Font.DemiBold
                                        fontSizeMode: Text.HorizontalFit; minimumPixelSize: 14
                                        Layout.fillWidth: true
                                        color: view.colors.delta(card.modelData.delta)
                                    }
                                }
                                Caption {
                                    Layout.fillWidth: true
                                    text: Pace.deadline(card.modelData)
                                }
                            }
                            HoverHandler { id: hover }
                            QQC.ToolTip.visible: hover.hovered
                            QQC.ToolTip.text: Pace.paceLabel(modelData) + " across " + modelData.provider
                                + "\nIncludes upcoming refills, weighted by plan price."
                                + "\nDaily budget avoids gaps before weekly resets."
                        }
                    }
                }
                RowLayout {
                    Layout.fillWidth: true
                    Label {
                        text: "Next 7 days" + (page.modelData === "All" && !page.stats.error ? "   ·   " + page.stats.remaining.toFixed(1) + "% left" : "")
                        font.weight: Font.DemiBold; font.pixelSize: 15
                    }
                    Item { Layout.fillWidth: true }
                    QQC.AbstractButton {
                        id: toggle
                        enabled: !!page.stats.measured
                        text: view.recent && enabled ? "Recent rate" : "Even use  ·  14.3% / day"
                        onClicked: view.recent = !view.recent
                        QQC.ToolTip.visible: hovered
                        QQC.ToolTip.text: enabled ? "Switch between even use and recent usage (up to 24h)"
                            : "Needs at least one hour of usage history per account"
                        contentItem: Caption { text: toggle.text + (toggle.enabled ? "  ⇄" : ""); color: toggle.enabled ? view.mint : view.soft }
                    }
                }
                Forecast {
                    colors: view.colors
                    Layout.fillWidth: true; Layout.fillHeight: true; implicitHeight: 135
                    line: page.modelData === "OpenAI" ? view.blue : page.modelData === "Claude" ? view.peach : view.mint
                    points: page.stats.points || []
                    now: view.now
                }
                Repeater {
                    model: (page.stats.pools || []).filter(p => p.delta <= -1)
                    Rectangle {
                        id: risk
                        required property var modelData
                        Layout.fillWidth: true; implicitHeight: 32; radius: 7
                        color: Qt.alpha(view.warning, 0.085)
                        Label {
                            anchors.fill: parent; anchors.leftMargin: 10; anchors.rightMargin: 10
                            verticalAlignment: Text.AlignVCenter; font.pixelSize: 12
                            color: view.warning
                            text: risk.modelData.provider + " may run out  ·  " + view.date(view.now + risk.modelData.gap*86400)
                        }
                    }
                }
                RowLayout {
                    Layout.fillWidth: true; Layout.topMargin: 2
                    Label { text: "Weekly resets by account"; font.weight: Font.DemiBold; font.pixelSize: 15 }
                    Item { Layout.fillWidth: true }
                    Caption { text: "Left     /     Solo pace" }
                }
                Repeater {
                    model: page.stats.accounts || []
                    ColumnLayout {
                        id: account
                        required property var modelData
                        required property int index
                        readonly property color tint: modelData.provider === "Claude" ? view.peach : view.blue
                        Layout.fillWidth: true
                        spacing: 5
                        RowLayout {
                            Layout.fillWidth: true; spacing: 7
                            ResetBadge {
                                colors: view.colors
                                number: account.index + 1
                                provider: account.modelData.provider
                            }
                            Label {
                                text: account.modelData.name
                                color: account.tint
                                font.weight: Font.DemiBold; font.capitalization: Font.Capitalize
                                Layout.maximumWidth: 95
                            }
                            Caption { text: account.modelData.plan }
                            Item { Layout.fillWidth: true }
                            Caption { text: view.date(account.modelData.limits.weekly.reset) }
                            Label {
                                Layout.preferredWidth: 55
                                horizontalAlignment: Text.AlignRight
                                text: account.modelData.remaining.toFixed(1) + "%"
                                font.weight: Font.DemiBold
                            }
                            Label {
                                Layout.preferredWidth: 58
                                horizontalAlignment: Text.AlignRight
                                text: Pace.signed(account.modelData.delta)
                                color: view.colors.delta(account.modelData.delta)
                                font.weight: Font.DemiBold
                                HoverHandler { id: paceHover }
                                QQC.ToolTip.visible: paceHover.hovered
                                QQC.ToolTip.text: "Balance at reset if this subscription alone continues at "
                                    + (view.recent && page.stats.measured ? "its recent rate" : "14.3% per day")
                                    + ". Negative means it would run out early."
                            }
                        }
                        Rectangle {
                            Layout.fillWidth: true; implicitHeight: 5; radius: 3; color: view.colors.line
                            Rectangle {
                                height: parent.height; radius: 3; color: account.tint
                                width: parent.width * account.modelData.remaining/100
                            }
                        }
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: 6
                            Caption {
                                id: estimate
                                readonly property var at: account.modelData.exhaustion
                                color: typeof at === "number" ? view.warning : view.soft
                                text: typeof at === "number" ? "At recent rate: empty " + view.date(at) : at
                                Layout.maximumWidth: parent.width
                                HoverHandler { id: estimateHover }
                                QQC.ToolTip.visible: estimateHover.hovered
                                QQC.ToolTip.text: account.modelData.sampleSeconds
                                    ? account.modelData.daily.toFixed(1) + "% / day over " +
                                      Pace.countdown(account.modelData.sampleSeconds / 86400) +
                                      "\nAssumes this account keeps its own recent rate."
                                    : "Estimates need at least one hour of history."
                            }
                            Caption {
                                Layout.fillWidth: true; horizontalAlignment: Text.AlignRight
                                text: view.details(account.modelData)
                            }
                        }
                    }
                }
                Rectangle {
                    visible: page.modelData !== "OpenAI"
                    Layout.fillWidth: true; implicitHeight: 1; color: view.colors.line
                }
                RowLayout {
                    visible: page.modelData !== "OpenAI"
                    Layout.fillWidth: true; spacing: 7
                    Caption { text: "Claude cache  ·  24h" }
                    Label {
                        color: view.cache && view.cache.input ? view.mint : view.soft
                        font.weight: Font.DemiBold
                        text: !view.cache ? "Unavailable" : !view.cache.input ? "No samples"
                            : (100 * view.cache.read / view.cache.input).toFixed(1) + "% read"
                    }
                    Item { Layout.fillWidth: true }
                    Caption {
                        visible: !!(view.cache && view.cache.input)
                        text: visible ? "Writes   5m  " + Pace.tokens(view.cache.five) +
                            "    1h  " + Pace.tokens(view.cache.hour) + (view.cache.unknown ? "  *" : "") : ""
                    }
                    HoverHandler { id: cacheHover }
                    QQC.ToolTip.visible: cacheHover.hovered
                    QQC.ToolTip.text: view.cache && view.cache.input ?
                        view.cache.requests + " sampled local requests · " + Pace.tokens(view.cache.read)
                        + " of " + Pace.tokens(view.cache.input) + " input tokens read from cache."
                        + (view.cache.unknown ? "\n* " + Pace.tokens(view.cache.unknown) + " writes with no TTL reported." : "")
                        : "Successful Claude requests observed on this device in the last day."
                }
                RowLayout {
                    visible: page.modelData !== "OpenAI"
                    Layout.fillWidth: true
                    spacing: 8
                    Caption { text: "API grant" }
                    Label {
                        text: view.credit ? view.credit.split(" of ")[0] : "Unavailable"
                        font.weight: Font.DemiBold
                    }
                    Label {
                        visible: !!view.grantPace
                        text: view.grantPace ? Pace.signed(view.grantPace.delta) : ""
                        color: view.grantPace ? view.colors.delta(view.grantPace.delta) : view.soft
                        font.weight: Font.DemiBold
                        HoverHandler { id: grantHover }
                        QQC.ToolTip.visible: grantHover.hovered
                        QQC.ToolTip.text: view.grantPace ? "Compared with even spending over the month before expiry.\n$"
                            + view.grantPace.daily.toFixed(2) + "/day left until expiry (UTC)." : ""
                    }
                    Caption { text: view.reviews; Layout.fillWidth: true; horizontalAlignment: Text.AlignHCenter }
                    Caption { text: (view.credit.split(" · ")[1] || "").replace(" (UTC)", "") }
                }
            }
    }
}
