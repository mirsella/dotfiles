import QtQuick

// A five-hour window: the fill is the share left, tinted by pace, and the
// tick marks where linear use would leave it.
Item {
    id: bar
    required property var window
    required property PaceColors colors
    required property color ink
    Rectangle {
        anchors.fill: parent
        radius: height / 2
        color: Qt.alpha(bar.ink, 0.15)
    }
    Rectangle {
        width: parent.width * Math.max(0, Math.min(100, bar.window.left)) / 100
        height: parent.height
        radius: height / 2
        color: bar.colors.delta(bar.window.delta)
    }
    Rectangle {
        readonly property real pace: bar.window.left - bar.window.delta
        x: Math.max(0, Math.min(parent.width - width, parent.width * pace / 100 - width / 2))
        y: -parent.height / 2
        width: 2
        height: parent.height * 2
        color: bar.ink
    }
}
