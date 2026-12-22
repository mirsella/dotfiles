import QtQuick

// Centered stand-in for the balances while there are none to show.
Item {
    id: notice
    required property var summary
    required property color ink
    visible: !!summary.error || !!summary.local
    Column {
        anchors.centerIn: parent
        width: parent.width
        Text {
            width: parent.width
            horizontalAlignment: Text.AlignHCenter
            elide: Text.ElideRight
            text: notice.summary.local ? "Local" : notice.summary.error || ""
            font.pixelSize: 12
            font.weight: Font.DemiBold
            color: notice.ink
        }
        Text {
            width: parent.width
            horizontalAlignment: Text.AlignHCenter
            elide: Text.ElideRight
            visible: !!text
            text: notice.summary.local ? "Native logins" : notice.summary.hint || ""
            font.pixelSize: 11
            color: Qt.alpha(notice.ink, 0.7)
        }
    }
}
