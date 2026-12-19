pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Layouts
import org.kde.kirigami as Kirigami
import "Pace.js" as Pace

MouseArea {
    id: panel
    required property var summary
    readonly property color ink: Kirigami.Theme.textColor
    readonly property PaceColors colors: PaceColors { dark: panel.ink.hslLightness > 0.5 }
    implicitWidth: 206
    implicitHeight: 36
    Layout.minimumWidth: implicitWidth
    Layout.preferredWidth: implicitWidth
    Layout.maximumWidth: implicitWidth
    hoverEnabled: true
    cursorShape: Qt.PointingHandCursor
    Rectangle {
        anchors.fill: parent
        radius: 7
        color: Qt.alpha(panel.ink, panel.containsMouse ? 0.09 : 0)
    }
    Forecast {
        anchors.left: parent.left
        anchors.verticalCenter: parent.verticalCenter
        width: 70
        height: Math.min(36, parent.height)
        compact: true
        colors: panel.colors
        summary: panel.summary
    }
    Column {
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        Text {
            visible: !!panel.summary.error || !!panel.summary.local
            text: panel.summary.local ? "Pace  ·  Local" : "Pace  —"
            color: panel.ink
        }
        Repeater {
            model: panel.summary.rows || []
            Row {
                id: row
                required property var modelData
                height: 17
                Item {
                    width: 45
                    height: parent.height
                    Text {
                        id: label
                        text: row.modelData.label
                        font.pixelSize: 12
                        color: panel.colors.accent(row.modelData.label)
                    }
                    Loader {
                        id: bar
                        readonly property var plan: row.modelData.plans?.find(p => p.session)
                        active: !!plan
                        anchors.top: label.bottom
                        anchors.topMargin: -1
                        sourceComponent: SessionBar {
                            width: label.width
                            height: 2
                            window: bar.plan.session
                            colors: panel.colors
                            ink: panel.ink
                        }
                    }
                }
                Text {
                    width: 40
                    horizontalAlignment: Text.AlignRight
                    text: row.modelData.missing ? "—" : Pace.percent(row.modelData.left)
                    font.pixelSize: 12
                    font.weight: Font.DemiBold
                    color: panel.ink
                }
                Text {
                    width: 48
                    horizontalAlignment: Text.AlignRight
                    text: row.modelData.missing ? "" : Pace.signed(row.modelData.delta)
                    font.pixelSize: 11
                    color: panel.colors.delta(row.modelData.delta || 0)
                }
            }
        }
    }
}
