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
    required property string reviews
    property string pendingRoute: ""
    property bool routeFailed: false
    property PaceColors colors: PaceColors {}
    readonly property var rows: summary.rows || []
    readonly property bool hasSplit: rows.some(r => r.plans.some(p => p.source && p.source.split))
    readonly property bool hasGap: rows.some(r => r.downtime > 0)
    readonly property bool hasCut: rows.some(r => r.cut)
    signal refresh()
    signal selectRoute(string mode)
    color: colors.surface
    radius: 12
    readonly property int rowHeight: 23
    readonly property int headerHeight: 92
    readonly property var labels: ["Runs out", "Reset"]
        .concat(hasSplit ? ["You / rest"] : [], hasGap ? ["Downtime"] : [], hasCut ? ["Est. cut"] : [])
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
        anchors.horizontalCenter: parent.horizontalCenter
        spacing: 5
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
        property bool risk: false
        height: view.rowHeight
        spacing: 5
        anchors.horizontalCenter: parent.horizontalCenter
        Label {
            anchors.verticalCenter: parent.verticalCenter
            text: parent.empty ? "Empty" : !parent.time ? "—" :
                  parent.time <= view.now ? "Now" : Pace.duration(parent.time - view.now)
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
            QQC.AbstractButton {
                id: refresh
                enabled: !view.loading && !view.pendingRoute
                Accessible.name: "Refresh usage"
                onClicked: view.refresh()
                contentItem: Caption {
                    text: view.loading ? "Updating…" : (view.report ?
                        Qt.formatDateTime(new Date(view.report.checked * 1000), "hh:mm") : "Retry") + "  ↻"
                    color: refresh.hovered || refresh.visualFocus ? view.colors.mint : view.colors.soft
                }
            }
        }
        Label { visible: !!view.summary.error; text: view.summary.error || ""; color: view.colors.soft }
        RowLayout {
            id: table
            visible: !view.summary.error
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
                            QQC.ToolTip.visible: explanation.hovered && (text === "Downtime" || text === "Runs out")
                            QQC.ToolTip.text: text === "Downtime" ? "Total time no plan is usable due to a weekly or five-hour limit." :
                                "When each plan is expected to run out before reset."
                        }
                    }
                }
            }
            Repeater {
                model: view.rows
                Item {
                    id: card
                    required property var modelData
                    readonly property var row: modelData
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
                        Balance { entry: card.row; large: true; height: 31 }
                        Row {
                            id: subscriptions
                            width: parent.width
                            Repeater {
                                model: card.row.plans
                                Column {
                                    id: sub
                                    required property var modelData
                                    width: metrics.width / card.row.plans.length
                                    Item {
                                        width: parent.width
                                        height: view.headerHeight - subscriptions.y - metrics.anchors.topMargin
                                        Caption {
                                            anchors.horizontalCenter: parent.horizontalCenter
                                            y: card.row.plans.length > 1 ? 0 : 7
                                            text: sub.modelData.plan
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
                                    }
                                    Timing { time: sub.modelData.reset }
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
                                        QQC.ToolTip.visible: attribution.hovered && !!split
                                        QQC.ToolTip.text: !split ? "" :
                                            "Share of measured usage · weekly points\nYou " +
                                            split.mine.toFixed(1) + " · Rest " + split.other.toFixed(1) + "\n" +
                                            Pace.duration(split.seconds) + " sampled · " +
                                            Qt.formatDateTime(new Date(split.from * 1000), "ddd d hh:mm") + " – " +
                                            Qt.formatDateTime(new Date(split.until * 1000), "ddd d hh:mm") +
                                            "\nRest includes other users and meter delays."
                                    }
                                }
                            }
                        }
                        Metric {
                            visible: view.hasGap
                            text: card.row.downtime == null ? "—" : card.row.downtime ? Pace.duration(card.row.downtime) : "0h"
                            color: card.row.downtime ? view.colors.negative : view.colors.soft
                        }
                        Metric {
                            visible: view.hasCut
                            text: card.row.cut ? "↓ " + card.row.cut + "%" : "—"
                            HoverHandler { id: slowdown }
                            QQC.ToolTip.visible: slowdown.hovered && !!card.row.cut
                            QQC.ToolTip.text: "Estimated cut to your usage to avoid downtime" +
                                (card.row.label === "Claude" ? "\nand keep Ultra until its last hour." : " until reset.")
                        }
                        Row {
                            width: parent.width
                            Repeater {
                                model: card.row.plans
                                Caption {
                                    required property var modelData
                                    visible: !!text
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
            Layout.preferredHeight: 132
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
                    Binding {
                        when: option.modelData.id === "auto"
                        target: autoHelp
                        property: "visible"
                        value: option.visible && (option.hovered || option.visualFocus)
                    }
                    Accessible.role: Accessible.RadioButton
                    Accessible.checked: selected
                    onClicked: if (!selected) view.selectRoute(modelData.id)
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
            text: view.routeFailed ? "Couldn't change Claude routing" :
                view.report && ["offline", "peer-off"].includes(view.report.sync) ? "Saved locally · peer not synced" : ""
            color: view.colors.negative
        }
        RowLayout {
            visible: !!view.credit
            Caption { text: "API grant" }
            Label { text: view.credit.split(" ")[0]; font.weight: Font.DemiBold }
            Caption { text: view.reviews; Layout.fillWidth: true; horizontalAlignment: Text.AlignHCenter }
            Caption { text: (view.credit.split(" · ")[1] || "").replace(" (UTC)", "") }
        }
    }
    Rectangle {
        id: autoHelp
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
                text: "Max first. Use Ultra's surplus for new chats when:"
                font.weight: Font.DemiBold
            }
            Label { text: "Max is >5 points over its 5h pace or Ultra resets within 24h." }
            Label { text: "Reserve = the higher of forecast and even pace, plus 2 points." }
            Label { text: "Last hour: favor Ultra. Move small chats if ≥1 point would expire." }
            Label {
                visible: !!text
                text: Pace.autoValues(view.rows, view.now)
                color: view.colors.peach
                font.weight: Font.DemiBold
                topPadding: 4
            }
        }
    }
}
