pragma ComponentBehavior: Bound
import QtQuick

Item {
    id: graph
    required property var points
    required property int now
    required property PaceColors colors
    property color line: colors.mint
    property bool compact: false
    readonly property real span: width - (compact ? 24 : 58)
    readonly property real depth: height - (compact ? 22 : 42)
    function px(time) { return (compact ? 12 : 16) + span * time / 7 }
    function py(value) { return (compact ? 11 : 16) + depth * (1 - value / 100) }
    function balance(time) {
        for (let i = 1; i < points.length; i++) {
            const p = points[i], q = points[i-1]
            if (p.time > time)
                return q.left + (p.left - q.left) * (time - q.time) / (p.time - q.time)
        }
        return points[points.length-1].left
    }
    onPointsChanged: chart.requestPaint()
    onLineChanged: chart.requestPaint()
    Canvas {
        id: chart
        anchors.fill: parent
        onPaint: {
            const c = getContext("2d")
            c.clearRect(0,0,width,height)
            if (!graph.points.length) return
            c.lineWidth = 1
            c.strokeStyle = graph.colors.line
            for (const value of [0,50,100]) {
                const y = graph.py(value)
                c.beginPath(); c.moveTo(graph.px(0), y); c.lineTo(graph.px(7), y); c.stroke()
            }
            const shade = c.createLinearGradient(0,graph.py(100),0,graph.py(0))
            shade.addColorStop(0,Qt.alpha(graph.line,0.17))
            shade.addColorStop(1,Qt.alpha(graph.line,0.01))
            c.fillStyle = shade
            c.beginPath()
            c.moveTo(graph.px(0),graph.py(0))
            for (const p of graph.points) c.lineTo(graph.px(p.time),graph.py(p.left))
            c.lineTo(graph.px(7),graph.py(0))
            c.closePath(); c.fill()
            c.lineWidth = 2.4
            c.lineJoin = "round"
            c.strokeStyle = graph.line
            c.beginPath()
            c.moveTo(graph.px(0),graph.py(graph.points[0].left))
            for (const p of graph.points) c.lineTo(graph.px(p.time),graph.py(p.left))
            c.stroke()
        }
    }
    Repeater {
        model: graph.compact ? [] : [0,50,100]
        Text {
            required property int modelData
            anchors.right: parent.right
            y: graph.py(modelData) - height / 2
            font.pixelSize: 11; color: graph.colors.soft
            text: modelData + "%"
        }
    }
    Repeater {
        model: graph.compact ? 0 : 8
        Text {
            required property int index
            x: graph.px(index) - width / 2
            anchors.bottom: parent.bottom
            font.pixelSize: 11; color: index ? graph.colors.soft : graph.line
            text: index ? Qt.formatDateTime(new Date((graph.now+index*86400)*1000), "ddd") : "Now"
        }
    }
    Repeater {
        model: graph.points.filter(p => p.refill)
        ResetBadge {
            required property var modelData
            x: Math.round(graph.px(modelData.time) - width / 2)
            y: Math.round(graph.py(modelData.left) - height / 2)
            implicitWidth: graph.compact ? 16 : 20
            colors: graph.colors
            number: modelData.refill
            provider: modelData.provider
        }
    }
    MouseArea {
        id: hover
        anchors.fill: parent
        hoverEnabled: true
        acceptedButtons: Qt.NoButton
        readonly property real time: Math.max(0, Math.min(7, (mouseX - graph.px(0)) / graph.span * 7))
        Rectangle {
            visible: hover.containsMouse
            x: graph.px(hover.time); y: 10; width: 1; height: graph.depth + 8
            color: graph.colors.soft
        }
        Rectangle {
            visible: hover.containsMouse && graph.points.length
            x: Math.max(0,Math.min(parent.width-width,graph.px(hover.time)-width/2))
            y: graph.points.length && graph.balance(hover.time) > 50 ? Math.max(0, graph.height - height) : 0
            color: graph.colors.text; radius: 6
            width: label.width+16; height: 25
            Text {
                id: label
                anchors.centerIn: parent; font.pixelSize: 12; color: graph.colors.surface; font.bold: true
                text: graph.points.length ? Qt.formatDateTime(new Date((graph.now + hover.time*86400)*1000),"ddd hh:mm")
                      + "   " + graph.balance(hover.time).toFixed(1) + "%" : ""
            }
        }
    }
}
