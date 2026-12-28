pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls as QQC
import QtQuick.Layouts
import "Pace.js" as Pace

Rectangle {
    id: view
    required property var summary
    required property var report
    required property bool loading
    required property int now
    required property string credit
    required property string turns
    property string pendingRoute: ""
    property bool routeFailed: false
    property PaceColors colors: PaceColors {}
    readonly property var rows: summary.rows || []
    readonly property bool hasSplit: rows.some(r => r.plans.some(p => p.source && p.source.split))
    readonly property bool hasBanked: rows.some(r => r.plans.some(p => p.banked?.length))
    readonly property bool hasGap: rows.some(r => r.wait)
    readonly property bool hasCut: visible && rows.some(r => r.cut !== undefined)
    signal refresh()
    signal selectRoute(string mode)
    color: colors.surface
    radius: 12
    readonly property int rowHeight: 23
    readonly property int headerHeight: 92
    readonly property var labels: ["Runs out", "Reset"]
        .concat(hasBanked ? ["Banked"] : [], hasSplit ? ["You / rest"] : [], hasGap ? ["Downtime"] : [], hasCut ? ["Est. cut"] : [])
    implicitWidth: 496
    implicitHeight: body.implicitHeight + 28

    component Label: Text {
        color: view.colors.text
        font.pixelSize: 13
        textFormat: Text.PlainText
        elide: Text.ElideRight
    }
    component Caption: Label { color: view.colors.soft; font.pixelSize: 12 }
    component Metric: Label {
        anchors.horizontalCenter: parent.horizontalCenter
        height: view.rowHeight
        verticalAlignment: Text.AlignVCenter
        font.pixelSize: 12
        font.weight: Font.Medium
        color: text === "—" ? view.colors.soft : view.colors.negative
    }
    component Balance: Row {
        required property var entry
        property bool large: false
        property bool estimated: false
        anchors.horizontalCenter: parent.horizontalCenter
        spacing: 5
        HoverHandler { id: balanceInfo }
        QQC.ToolTip.visible: balanceInfo.hovered && estimated
        QQC.ToolTip.text: "OpenAI only reports whole percents.\nThe decimal is estimated from your use since the last change."
        Label {
            id: amount
            text: Pace.percent(parent.entry.left)
            font.weight: Font.DemiBold
            font.pixelSize: parent.large ? 22 : 13
        }
        Label {
            anchors.baseline: amount.baseline
            text: parent.entry.missing ? "" : Pace.signed(parent.entry.delta)
            color: view.colors.delta(parent.entry.delta || 0)
            font.pixelSize: parent.large ? 13 : 11
        }
    }
    component Timing: Row {
        required property var time
        property bool empty: false
        property string span: ""
        property bool risk: false
        height: view.rowHeight
        spacing: 5
        anchors.horizontalCenter: parent.horizontalCenter
        Label {
            anchors.verticalCenter: parent.verticalCenter
            text: parent.span || (parent.empty ? "Empty" : !parent.time ? "—" :
                  parent.time <= view.now ? "Now" : Pace.duration(parent.time - view.now))
            color: parent.risk ? view.colors.negative : view.colors.text
            font.weight: Font.Medium
        }
        Caption {
            anchors.verticalCenter: parent.verticalCenter
            visible: !!text
            text: parent.empty || !parent.time ? "" :
                  Qt.formatDateTime(new Date(Math.round(parent.time / 60) * 60000), "ddd d hh:mm")
            font.pixelSize: 11
        }
    }
    ColumnLayout {
        id: body
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.top: parent.top
        anchors.margins: 14
        spacing: 9
        RowLayout {
            Label { text: "Weekly balance"; font.pixelSize: 17; font.weight: Font.DemiBold }
            Item { Layout.fillWidth: true }
            Caption {
                readonly property bool down: !!view.summary.error && !view.summary.loading
                text: view.report ? (view.report.gateway || "Local") + (down ? " · offline" : "") :
                      (down ? "Offline" : "")
                color: down ? view.colors.negative : view.colors.mint
                HoverHandler { id: gatewayInfo }
                QQC.ToolTip.visible: gatewayInfo.hovered
                QQC.ToolTip.text: down ? "No current quota report. Run host-tools cliproxy status." :
                    view.summary.local ? "Each app uses its own provider login." :
                    "Last successful quota check. Run host-tools cliproxy status to check Predator."
            }
            QQC.AbstractButton {
                id: refresh
                enabled: !view.loading && !view.pendingRoute
                Accessible.name: "Refresh usage"
                onClicked: view.refresh()
                contentItem: Caption {
                    text: view.loading ? "Updating…" : view.summary.local ? "Refresh  ↻" : (view.report ?
                        Qt.formatDateTime(new Date(view.report.checked * 1000), "hh:mm") : "Retry") + "  ↻"
                    color: refresh.hovered || refresh.visualFocus ? view.colors.mint : view.colors.soft
                }
            }
        }
        Label { visible: !!view.summary.error; text: [view.summary.error, view.summary.hint].filter(Boolean).join(" · "); color: view.colors.soft }
        Label {
            visible: !!view.summary.local
            text: "Apps use their own logins. Shared limits and routing are off."
            color: view.colors.soft
        }
        RowLayout {
            id: table
            visible: view.rows.length > 0
            spacing: 6
            Column {
                Layout.alignment: Qt.AlignTop
                Layout.preferredWidth: 67
                Item { width: 1; height: view.headerHeight }
                Repeater {
                    model: view.labels
                    Rectangle {
                        required property string modelData
                        required property int index
                        width: table.width
                        height: view.rowHeight
                        color: index % 2 ? "transparent" : Qt.alpha(view.colors.text, 0.055)
                        radius: 4
                        Caption {
                            anchors.verticalCenter: parent.verticalCenter
                            x: 5
                            text: parent.modelData
                            HoverHandler { id: explanation }
                            QQC.ToolTip.visible: explanation.hovered && !!QQC.ToolTip.text
                            QQC.ToolTip.text: ({
                                "Runs out": "Red means the plan may run out more than 15 minutes before its next reset.\nThe second Claude plan only turns red if a wait would also exceed an hour.",
                                "Banked": "Time left to use a banked limit reset.",
                                "Downtime": "Longest time with no usable plan at your predicted pace, and when it starts."
                            })[text] ?? ""
                        }
                    }
                }
            }
            Repeater {
                model: view.rows.length
                Item {
                    id: card
                    required property int index
                    readonly property var row: view.rows[index]
                    readonly property color accent: view.colors.accent(row.label)
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    Layout.preferredWidth: 110 * row.plans.length
                    implicitHeight: metrics.implicitHeight + 5
                    Rectangle {
                        x: -3
                        width: 1
                        height: parent.height
                        color: view.colors.line
                    }
                    Column {
                        id: metrics
                        anchors.top: parent.top
                        anchors.topMargin: 5
                        width: parent.width
                        Label {
                            anchors.horizontalCenter: parent.horizontalCenter
                            text: card.row.label
                            color: card.accent
                            font.weight: Font.DemiBold
                            height: 17
                        }
                        Balance {
                            entry: card.row
                            large: true
                            height: 31
                            estimated: card.row.plans.some(p => p.source?.estimated != null)
                        }
                        Row {
                            id: subscriptions
                            width: parent.width
                            Repeater {
                                model: card.row.plans
                                Column {
                                    id: sub
                                    required property var modelData
                                    required property int index
                                    width: metrics.width / card.row.plans.length
                                    Item {
                                        width: parent.width
                                        height: view.headerHeight - subscriptions.y - metrics.anchors.topMargin
                                        Caption {
                                            anchors.horizontalCenter: parent.horizontalCenter
                                            y: card.row.plans.length > 1 ? 0 : 7
                                            text: sub.modelData.plan
                                            color: !card.row.routes ? view.colors.soft :
                                                sub.index ? view.colors.mint : view.colors.peach
                                        }
                                        Balance {
                                            visible: card.row.plans.length > 1
                                            y: 15
                                            entry: sub.modelData
                                        }
                                    }
                                    Timing {
                                        time: sub.modelData.empty
                                        empty: sub.modelData.left === 0
                                        risk: !!sub.modelData.risk
                                        HoverHandler { id: timingInfo }
                                        QQC.ToolTip.visible: timingInfo.hovered && !sub.modelData.missing
                                        QQC.ToolTip.text: Pace.weeklyTiming(sub.modelData,
                                            t => Qt.formatDateTime(new Date(t * 1000), "ddd d hh:mm"))
                                    }
                                    Timing { time: sub.modelData.reset }
                                    Timing {
                                        visible: view.hasBanked
                                        time: sub.modelData.banked?.[0]?.ends
                                        HoverHandler { id: bankedInfo }
                                        QQC.ToolTip.visible: bankedInfo.hovered && !!time
                                        QQC.ToolTip.text: !time ? "" : Pace.bankedResets(sub.modelData.banked,
                                            t => Qt.formatDateTime(new Date(t * 1000), "ddd d hh:mm"))
                                    }
                                    Item {
                                        visible: view.hasSplit
                                        width: parent.width
                                        height: view.rowHeight
                                        readonly property var split: sub.modelData.source && sub.modelData.source.split
                                        Caption {
                                            anchors.centerIn: parent
                                            text: Pace.usageSplit(parent.split)
                                            font.pixelSize: 11
                                        }
                                        HoverHandler { id: attribution }
                                        QQC.ToolTip.visible: attribution.hovered
                                        QQC.ToolTip.text: !split ? "Too few readings with and without gateway calls\nthis week to tell your usage from the rest." :
                                            "Share of measured usage · weekly points\nYou " +
                                            split.mine.toFixed(1) + " · Rest " + split.other.toFixed(1) + "\n" +
                                            Pace.duration(split.seconds) + " sampled · " +
                                            Qt.formatDateTime(new Date(split.from * 1000), "ddd d hh:mm") + " – " +
                                            Qt.formatDateTime(new Date(split.until * 1000), "ddd d hh:mm") +
                                            Pace.directUsage(split) +
                                            (split.hermes == null ? "" : "\nOf the rest: ≈" + split.hermes.toFixed(1) + " points from Hermes.") +
                                            "\nRest includes untracked use and meter delays."
                                    }
                                }
                            }
                        }
                        Timing {
                            readonly property var wait: card.row.wait
                            visible: view.hasGap
                            time: wait?.start
                            span: wait ? Pace.duration(wait.end - wait.start) : wait === null ? "None" : ""
                            risk: Pace.tooLong(wait)
                            HoverHandler { id: waitInfo }
                            QQC.ToolTip.visible: waitInfo.hovered && !!wait
                            QQC.ToolTip.text: !wait ? "" : (wait.capped ?
                                "Waiting for a five-hour limit. There's still weekly balance." :
                                "No weekly balance left until a reset.") +
                                "\nTotal downtime: " + Pace.duration(card.row.downtime) + "."
                        }
                        Metric {
                            visible: view.hasCut
                            text: !visible || card.row.cut === undefined ? "—" :
                                card.row.cut === null ? "Unavoidable" : "↓ " + card.row.cut + "%"
                            HoverHandler { id: slowdown }
                            QQC.ToolTip.visible: slowdown.hovered && card.row.cut !== undefined
                            QQC.ToolTip.text: !visible ? "" : card.row.cut === null ?
                                "Even if you stop now, expect a wait of more than an hour." :
                                "Estimated cut to keep every wait within an hour."
                        }
                        // One compact line per five-hour window, started or not.
                        Repeater {
                            model: card.row.plans.filter(p => p.session)
                            RowLayout {
                                id: session
                                required property var modelData
                                readonly property var window: modelData.session
                                x: 8
                                width: metrics.width - 16
                                spacing: 6
                                Caption {
                                    text: card.row.plans.length > 1 ? session.modelData.plan + " 5h" : "5h"
                                    font.pixelSize: 11
                                }
                                Label {
                                    text: Pace.percent(session.window.left)
                                    color: session.window.left <= 0 ? view.colors.negative : view.colors.text
                                    font.weight: Font.Medium
                                }
                                Label {
                                    visible: !!session.window.reset
                                    text: Pace.signed(session.window.delta)
                                    color: view.colors.delta(session.window.delta)
                                    font.pixelSize: 11
                                }
                                SessionBar {
                                    Layout.fillWidth: true
                                    Layout.minimumWidth: 24
                                    implicitHeight: 4
                                    window: session.window
                                    colors: view.colors
                                    ink: view.colors.text
                                }
                                Caption {
                                    // Single-plan cards are too narrow; the tooltip keeps the reset.
                                    visible: session.width >= 204
                                    text: session.window.reset ? "resets in " + Pace.duration(session.window.reset - view.now) : "not started"
                                    font.pixelSize: 11
                                }
                                HoverHandler { id: sessionInfo }
                                QQC.ToolTip.visible: sessionInfo.hovered
                                QQC.ToolTip.text: !session.window.reset ? session.modelData.plan + " five-hour window starts with your next message." :
                                    session.modelData.plan + " five-hour window · " + Pace.percent(session.window.left) +
                                    " left, " + Pace.signed(session.window.delta) + " vs linear pace (tick).\nResets " +
                                    Qt.formatDateTime(new Date(session.window.reset * 1000), "ddd d hh:mm") + "."
                            }
                        }
                        Row {
                            width: parent.width
                            visible: card.row.plans.some(p => p.details)
                            Repeater {
                                model: card.row.plans
                                Caption {
                                    required property var modelData
                                    text: modelData.details || ""
                                    font.pixelSize: 11
                                    width: metrics.width / card.row.plans.length
                                    wrapMode: Text.Wrap
                                    horizontalAlignment: Text.AlignHCenter
                                }
                            }
                        }
                    }
                    Rectangle {
                        visible: card.row.plans.length > 1
                        anchors.horizontalCenter: parent.horizontalCenter
                        y: subscriptions.y + metrics.y
                        width: 1
                        height: subscriptions.height
                        color: view.colors.line
                    }
                }
            }
        }
        Forecast {
            summary: view.summary
            colors: view.colors
            visible: rows.length > 0
            Layout.fillWidth: true
            Layout.preferredHeight: 132 + routeHeight
        }
        RowLayout {
            id: routing
            visible: !view.summary.error && !!view.report && view.report.accounts.filter(a => a.provider === "Claude").length === 2
            Caption { text: "Claude → " + Pace.preference(view.report, view.now); Layout.fillWidth: true }
            Repeater {
                model: Pace.routes
                QQC.AbstractButton {
                    id: option
                    required property var modelData
                    readonly property bool selected: modelData.id === (view.pendingRoute || (view.report && view.report.routing))
                    text: modelData.label
                    padding: 7
                    enabled: !view.pendingRoute && !view.loading
                    hoverEnabled: true
                    readonly property bool wantsHelp: visible && modelData.id === "paced-reset" && (hovered || visualFocus)
                    onWantsHelpChanged: {
                        if (wantsHelp && !view.pendingRoute) delay.restart()
                        else {
                            delay.stop()
                            pacedHelp.visible = false
                        }
                    }
                    Timer {
                        id: delay
                        interval: 450
                        onTriggered: pacedHelp.visible = true
                    }
                    Accessible.role: Accessible.RadioButton
                    Accessible.checked: selected
                    onClicked: {
                        delay.stop()
                        pacedHelp.visible = false
                        if (!selected) view.selectRoute(modelData.id)
                    }
                    background: Rectangle {
                        radius: 6
                        color: option.selected ? view.colors.peach : Qt.alpha(view.colors.text, option.hovered ? 0.15 : 0.07)
                        border.color: option.visualFocus ? view.colors.text : "transparent"
                    }
                    contentItem: Caption {
                        text: option.text
                        color: option.selected ? view.colors.surface : view.colors.text
                        font.weight: option.selected ? Font.DemiBold : Font.Normal
                    }
                }
            }
        }
        Caption {
            visible: !!text
            text: view.routeFailed ? "Couldn't change Claude routing" : ""
            color: view.colors.negative
        }
        RowLayout {
            visible: !!view.credit
            Caption { text: "API grant" }
            Label { text: view.credit.split(" ")[0]; font.weight: Font.DemiBold }
            Caption {
                readonly property var grant: view.report?.grant
                text: [view.turns, grant?.dailyTarget != null ? "$" + grant.dailyTarget.toFixed(2) + "/day" : ""].filter(Boolean).join(" · ")
                Layout.fillWidth: true
                horizontalAlignment: Text.AlignHCenter
                HoverHandler { id: expiry }
                QQC.ToolTip.visible: expiry.hovered && grant?.dailyTarget != null
                QQC.ToolTip.text: !grant ? "" : "Daily spend to use the grant before expiry. $" +
                    (grant.reserved || 0).toFixed(2) + " reserved across both machines.\n" +
                    (grant.unused == null ? "Learning your spending rate." :
                        "$" + grant.unused.toFixed(2) + " projected unused at $" + grant.dailySpend.toFixed(2) + "/day.")
            }
            Caption { text: (view.credit.split(" · ")[1] || "").replace(" (UTC)", "") }
        }
    }
    Rectangle {
        id: pacedHelp
        visible: false
        x: body.x
        y: body.y + routing.y - height - 6
        width: routing.width
        height: help.height + 20
        radius: 7
        color: view.colors.surface
        border.color: view.colors.soft
        Column {
            id: help
            x: 12
            y: 10
            spacing: 4
            Label {
                text: "Aim to run out 15 minutes before each weekly reset."
                font.weight: Font.DemiBold
            }
            Label { text: "Start on the plan that resets first, unless it's running short." }
            Label { text: "If Max resets first and Ultra can cover, use Max up." }
            Label { text: "Skip Max while its 5h limit is behind pace and Ultra can cover." }
            Label { text: "In the last 12h, small chats can move to the other plan" }
            Label { text: "if it can cover the gap. In the last 2h, use expiring surplus." }
        }
    }
}
