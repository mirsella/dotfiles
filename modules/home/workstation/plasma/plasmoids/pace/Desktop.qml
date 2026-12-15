pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Layouts
import "Pace.js" as Pace

Item {
    id: view
    required property var summary
    required property int now
    property PaceColors colors: PaceColors {}
    signal refresh()
    Layout.minimumWidth: 236
    Layout.minimumHeight: 164

    component Label: Text {
        font.pixelSize: 12
        color: view.colors.text
        textFormat: Text.PlainText
        elide: Text.ElideRight
    }
    ColumnLayout {
        anchors.fill: parent
        spacing: 4
        RowLayout {
            Layout.fillWidth: true
            Label { text: "Weekly pace"; font.pixelSize: 18; font.weight: Font.DemiBold }
            Item { Layout.fillWidth: true }
            Label { text: view.summary.error ? "" : view.summary.remaining.toFixed(1) + "% left"; color: view.colors.soft }
        }
        Label {
            Layout.fillWidth: true
            Layout.fillHeight: true
            visible: !!view.summary.error
            horizontalAlignment: Text.AlignHCenter; verticalAlignment: Text.AlignVCenter
            text: (view.summary.error || "") + "\nClick to refresh"
            TapHandler { onTapped: view.refresh() }
        }
        RowLayout {
            visible: !view.summary.error
            Layout.fillWidth: true
            spacing: 6
            Repeater {
                model: view.summary.pools || []
                RowLayout {
                    id: pool
                    required property var modelData
                    Layout.fillWidth: true
                    Layout.preferredWidth: 1
                    spacing: 4
                    Label {
                        text: pool.modelData.provider
                        color: view.colors.provider(text)
                        font.weight: Font.DemiBold
                    }
                    Label {
                        text: Math.round(pool.modelData.remaining) + "%"
                        font.weight: Font.Bold
                        font.pixelSize: view.width < 310 ? 14 : 16
                    }
                    Label {
                        Layout.fillWidth: true
                        text: Pace.signed(pool.modelData.delta)
                        color: view.colors.delta(pool.modelData.delta)
                        fontSizeMode: Text.HorizontalFit; minimumPixelSize: 10
                    }
                }
            }
        }
        Forecast {
            visible: !view.summary.error
            Layout.fillWidth: true; Layout.fillHeight: true
            colors: view.colors
            compact: true
            points: view.summary.points || []
            now: view.now
        }
        Repeater {
            model: view.summary.accounts || []
            RowLayout {
                id: row
                required property var modelData
                required property int index
                Layout.fillWidth: true
                spacing: 5
                ResetBadge {
                    colors: view.colors; provider: row.modelData.provider
                    number: row.index + 1; implicitWidth: 16
                }
                Label {
                    Layout.fillWidth: true
                    text: row.modelData.name
                    font.capitalization: Font.Capitalize; font.weight: Font.DemiBold
                }
                Label { text: Pace.countdown(row.modelData.time); color: view.colors.soft }
                Label {
                    Layout.preferredWidth: 52; horizontalAlignment: Text.AlignRight
                    text: row.modelData.remaining.toFixed(1) + "%"
                    font.weight: Font.DemiBold
                }
                Label {
                    Layout.preferredWidth: 55; horizontalAlignment: Text.AlignRight
                    text: Pace.signed(row.modelData.delta)
                    color: view.colors.delta(row.modelData.delta)
                }
            }
        }
    }
}
