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
    ColumnLayout {
        anchors.fill: parent
        spacing: 5
        Text {
            text: "Weekly balance"
            font.pixelSize: 17
            font.weight: Font.DemiBold
            color: view.colors.text
        }
        Notice {
            summary: view.summary
            ink: view.colors.text
            Layout.fillWidth: true
            Layout.fillHeight: true
        }
        Forecast {
            visible: (view.summary.rows || []).length > 0
            summary: view.summary
            compact: true
            colors: view.colors
            Layout.fillWidth: true
            Layout.fillHeight: true
        }
        Repeater {
            model: view.summary.rows || []
            RowLayout {
                id: row
                required property var modelData
                Text {
                    text: row.modelData.label
                    font.pixelSize: 12
                    color: view.colors.accent(row.modelData.label)
                    Layout.fillWidth: true
                    elide: Text.ElideRight
                }
                Text {
                    text: row.modelData.missing ? "—" : Pace.percent(row.modelData.left)
                    font.pixelSize: 13
                    font.weight: Font.DemiBold
                    color: view.colors.text
                }
                Text {
                    Layout.preferredWidth: 52
                    horizontalAlignment: Text.AlignRight
                    text: row.modelData.missing ? "" : Pace.signed(row.modelData.delta)
                    color: view.colors.delta(row.modelData.delta || 0)
                    font.pixelSize: 12
                }
                Text {
                    Layout.preferredWidth: 64
                    horizontalAlignment: Text.AlignRight
                    text: row.modelData.reset ? "↻ " + Pace.duration(row.modelData.reset - view.now) : "—"
                    font.pixelSize: 12
                    color: view.colors.soft
                }
            }
        }
    }
    TapHandler { onTapped: view.refresh() }
}
