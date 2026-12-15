pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Layouts
import org.kde.kirigami as Kirigami
import "Pace.js" as Pace

MouseArea {
    id: panel
    required property var summary
    readonly property bool dark: Kirigami.Theme.backgroundColor.hslLightness < 0.5
    readonly property color ink: Kirigami.Theme.textColor
    readonly property color accent: dark ? "#7ce6c6" : "#006952"
    function tint(provider) {
        return provider === "Claude" ? (dark ? "#ffb78d" : "#9c420d") : (dark ? "#79beff" : "#0059ad")
    }
    implicitWidth: 154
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
    Canvas {
        anchors.left: parent.left
        anchors.leftMargin: 6
        anchors.verticalCenter: parent.verticalCenter
        width: 47; height: 29
        readonly property var points: panel.summary.points || []
        readonly property color tint: panel.accent
        function px(p) { return 3 + (width-6)*p.time/7 }
        function py(p) { return 3 + (height-6)*(1-p.left/100) }
        onPointsChanged: requestPaint()
        onTintChanged: requestPaint()
        onPaint: {
            const c = getContext("2d")
            c.clearRect(0,0,width,height)
            if (!points.length) return
            c.lineWidth = 1.8
            c.lineJoin = "round"
            c.strokeStyle = tint
            c.fillStyle = Qt.alpha(tint,0.12)
            c.beginPath()
            for (let i = 0; i < points.length; i++) {
                const x = px(points[i])
                const y = py(points[i])
                if (i === 0) c.moveTo(x,y)
                else c.lineTo(x,y)
            }
            c.stroke()
            c.lineTo(width-3,height); c.lineTo(3,height)
            c.closePath(); c.fill()
            c.lineWidth = 1
            c.strokeStyle = panel.dark ? "#15212a" : "#ffffff"
            for (const point of points) {
                if (!point.refill) continue
                c.beginPath()
                c.fillStyle = panel.tint(point.provider)
                c.arc(px(point), py(point), 2.8, 0, 2*Math.PI)
                c.fill(); c.stroke()
            }
        }
    }
    Column {
        anchors.right: parent.right; anchors.rightMargin: 5
        anchors.verticalCenter: parent.verticalCenter
        width: 94
        Text {
            visible: !!panel.summary.error
            text: "—"; color: panel.ink
        }
        Repeater {
            model: panel.summary.pools || []
            Row {
                id: row
                required property var modelData
                readonly property real delta: modelData.delta
                spacing: 5
                Text {
                    width: 39; height: 17
                    horizontalAlignment: Text.AlignRight; verticalAlignment: Text.AlignVCenter
                    color: panel.tint(row.modelData.provider)
                    text: Math.round(row.modelData.remaining) + "%"
                    font.pixelSize: 13; font.weight: Font.Bold
                }
                Text {
                    width: 50; height: 17
                    verticalAlignment: Text.AlignVCenter
                    color: Math.abs(row.delta) < 1 ? panel.ink : row.delta > 0 ? panel.accent
                        : (panel.dark ? "#ff9898" : "#af1938")
                    text: Pace.signed(row.delta)
                    font.pixelSize: 12; font.weight: Font.DemiBold
                    fontSizeMode: Text.HorizontalFit; minimumPixelSize: 10
                }
            }
        }
    }
}
