pragma ComponentBehavior: Bound
import QtQuick
import "Pace.js" as Pace

Item {
    id: graph
    required property var summary
    required property PaceColors colors
    property bool compact: false
    readonly property var rows: (summary.rows || []).filter(r => !r.missing)
    readonly property var claude: rows.find(r => r.routes)
    // The "New chats" strip and the gap around it. Previews drop its labels.
    readonly property int stripHeight: compact ? 4 : 16
    readonly property int routeHeight: claude ? stripHeight + (compact ? 1 : 5) : 0
    readonly property bool tiny: height <= 40
    readonly property real start: summary.start || 0
    readonly property real end: summary.end || 0
    readonly property real inset: compact ? 4 : 36
    readonly property real span: width - inset - (compact ? 4 : 16)
    readonly property real depth: height - (compact ? 9 : 34) - routeHeight
    readonly property int ceiling: 150
    readonly property var levels: [0, 50, 100, ceiling]
    function px(t) { return inset + span * (t - start) / (end - start) }
    function py(left) { return (compact ? 5 : 10) + depth * (1 - left / ceiling) }
    readonly property var midnights: ticks(0)
    function ticks(hour) {
        if (!rows.length) return []
        const times = []
        const date = new Date(start * 1000)
        date.setHours(hour, 0, 0, 0)
        for (; date.getTime() < end * 1000; date.setDate(date.getDate() + 1)) {
            const t = date.getTime() / 1000
            if (t >= start) times.push(t)
        }
        return times
    }
    onRowsChanged: chart.requestPaint()
    onRouteHeightChanged: chart.requestPaint()
    Connections {
        target: graph.colors
        function onDarkChanged() { chart.requestPaint() }
    }
    Canvas {
        id: chart
        anchors.fill: parent
        visible: graph.rows.length > 0
        // The same work costs the same combined capacity in either plan.
        // Draw the first plan below the split and the second up to the total.
        function allocation(c, row) {
            const ultra = row.plans[0].points
            const checked = graph.summary.checked
            const baseline = graph.py(0)
            c.beginPath()
            c.moveTo(graph.px(checked), baseline)
            for (const [t,v] of ultra)
                if (t >= checked) c.lineTo(graph.px(t), graph.py(v))
            c.lineTo(graph.px(graph.end), baseline)
            c.fillStyle = Qt.alpha(graph.colors.peach, graph.tiny ? 0.55 : 0.14)
            c.fill()
            c.beginPath()
            for (const [t,v] of row.points)
                if (t >= checked) c.lineTo(graph.px(t), graph.py(v))
            for (let i = ultra.length - 1; i >= 0 && ultra[i][0] >= checked; --i)
                c.lineTo(graph.px(ultra[i][0]), graph.py(ultra[i][1]))
            c.fillStyle = Qt.alpha(graph.colors.mint, graph.tiny ? 0.60 : 0.20)
            c.fill()
        }
        function routeColor(dest) {
            return dest < 0 ? graph.colors.negative : dest ? graph.colors.mint : graph.colors.peach
        }
        function routeSpans(row) {
            return row.routes.map(([start, dest], i) =>
                [graph.px(start), graph.px(row.routes[i + 1]?.[0] ?? graph.end), dest])
        }
        // Routes can switch several times per pixel, which would blur both colors
        // together. Give each block to whichever of its plans is owed
        // the most time so far.
        function newChatBlocks(c, row) {
            const size = 2, right = graph.px(graph.end)
            const spans = routeSpans(row)
            const owed = new Map()
            for (let from = Math.round(spans[0][0]); from < right; from += size) {
                const to = Math.min(from + size, right)
                const here = spans.filter(([start, end]) => start < to && end > from)
                for (const [start, end, dest] of here)
                    owed.set(dest, (owed.get(dest) ?? 0) + Math.min(to, end) - Math.max(from, start))
                const dest = here.reduce((a, b) => owed.get(b[2]) > owed.get(a[2]) ? b : a)[2]
                owed.set(dest, owed.get(dest) - (to - from))
                c.fillStyle = routeColor(dest)
                c.fillRect(from, height - graph.stripHeight, to - from, graph.stripHeight)
            }
        }
        function newChats(c, row) {
            const y = height - graph.routeHeight
            c.font = "11px sans-serif"
            c.textAlign = "center"
            for (const [x, end, dest] of routeSpans(row)) {
                const w = end - x
                c.fillStyle = routeColor(dest)
                c.fillRect(x, y, w, graph.stripHeight)
                const label = dest < 0 ? "Limited" : row.plans[dest].plan
                if (w < 30 || c.measureText(label).width + 8 > w) continue
                c.fillStyle = graph.colors.surface
                c.fillText(label, x + w / 2, y + 12)
            }
        }
        onPaint: {
            const c = getContext("2d")
            c.clearRect(0, 0, width, height)
            c.lineWidth = 1
            c.strokeStyle = graph.colors.line
            for (const left of graph.levels) {
                c.beginPath()
                c.moveTo(graph.inset, graph.py(left))
                c.lineTo(graph.inset + graph.span, graph.py(left))
                c.stroke()
            }
            for (const midnight of graph.midnights) {
                const x = Math.floor(graph.px(midnight)) + 0.5
                c.beginPath()
                c.moveTo(x, graph.py(graph.ceiling))
                c.lineTo(x, graph.py(0))
                c.stroke()
            }
            const nowX = graph.px(graph.summary.checked)
            if (graph.claude) {
                allocation(c, graph.claude)
                if (graph.compact) newChatBlocks(c, graph.claude)
                else newChats(c, graph.claude)
            }
            c.strokeStyle = graph.colors.soft
            c.beginPath()
            c.moveTo(nowX, graph.py(graph.ceiling))
            c.lineTo(nowX, graph.py(0))
            c.stroke()
            for (const row of graph.rows) {
                c.strokeStyle = graph.colors.accent(row.label)
                c.fillStyle = c.strokeStyle
                c.lineWidth = graph.compact ? 1.6 : 2.4
                const points = row.points
                const current = Pace.valueAt(points, graph.summary.checked)
                if (current > 0) {
                    c.beginPath()
                    c.arc(nowX, graph.py(current), graph.compact ? 2 : 4, 0, 2 * Math.PI)
                    c.fill()
                }
                // Canvas in Qt Quick lacks setLineDash. Space dashes along
                // the time axis, interpolating across partial hours.
                const step = graph.tiny ? 4 : graph.compact ? 6 : 10
                c.beginPath()
                for (let i = 1; i < points.length; ++i) {
                    const a = points[i-1], b = points[i]
                    // Leave empty intervals blank, including in the recorded history.
                    if (a[1] === 0 && b[1] === 0) continue
                    const x0 = graph.px(a[0]), x1 = graph.px(b[0])
                    const y0 = graph.py(a[1]), y1 = graph.py(b[1])
                    if (a[0] < graph.summary.checked) {
                        if (i === 1 || a[1] === 0) c.moveTo(x0, y0)
                        c.lineTo(x1, y1)
                        continue
                    }
                    if (a[0] === b[0]) {
                        c.moveTo(x0, y0)
                        c.lineTo(x1, y1)
                        continue
                    }
                    const slope = (y1 - y0) / (x1 - x0)
                    for (let x = nowX + step * Math.floor((x0 - nowX) / step); x < x1; x += step) {
                        const from = Math.max(x, x0), to = Math.min(x + step * 0.62, x1)
                        if (to <= from) continue
                        c.moveTo(from, y0 + (from - x0) * slope)
                        c.lineTo(to, y0 + (to - x0) * slope)
                    }
                }
                c.stroke()
                for (let i = 1; i < points.length; ++i) {
                    if (points[i][0] !== points[i-1][0] || points[i][1] === 0) continue
                    c.beginPath()
                    c.arc(graph.px(points[i][0]), graph.py(points[i][1]), graph.tiny ? 1.6 : 3, 0, 2 * Math.PI)
                    c.fill()
                }
            }
        }
    }
    Text {
        visible: !graph.compact && graph.routeHeight > 0
        y: graph.height - graph.routeHeight + 1
        color: graph.colors.soft
        font.pixelSize: 11
        text: graph.px(graph.summary.checked) >= 70 ? "New chats" : "New"
    }
    Repeater {
        model: graph.compact || !graph.rows.length ? [] : graph.levels
        Text {
            required property int modelData
            y: graph.py(modelData) - height / 2
            color: graph.colors.soft
            font.pixelSize: 11
            text: modelData + "%"
        }
    }
    Repeater {
        model: graph.compact ? [] : graph.ticks(12)
        Text {
            required property real modelData
            x: graph.px(modelData) - width / 2
            y: graph.py(0) + 6
            color: graph.colors.soft
            font.pixelSize: 11
            text: Qt.formatDateTime(new Date(modelData * 1000), "ddd d")
        }
    }
    MouseArea {
        id: scrub
        x: graph.inset
        width: graph.span
        height: parent.height
        enabled: !graph.compact && graph.rows.length > 0
        hoverEnabled: enabled
        acceptedButtons: Qt.NoButton
        cursorShape: Qt.CrossCursor
        readonly property real time: {
            if (!containsMouse || !enabled) return graph.summary.checked || 0
            const t = graph.start + mouseX / width * (graph.end - graph.start)
            let nearest = graph.summary.checked
            for (const row of graph.rows)
                for (const p of row.plans)
                    for (const r of p.refills || [])
                        if (Math.abs(t - r) < Math.abs(t - nearest)) nearest = r
            return Math.abs(graph.px(nearest) - x - mouseX) < 3 ? nearest : t
        }
        readonly property real cursorX: graph.rows.length ? graph.px(time) - x : 0
        Rectangle {
            visible: scrub.containsMouse
            x: scrub.cursorX
            y: graph.py(graph.ceiling)
            width: 1
            height: graph.depth
            color: graph.colors.soft
        }
        Repeater {
            model: scrub.containsMouse ? graph.rows : []
            Rectangle {
                required property var modelData
                readonly property var amount: Pace.valueAt(modelData.points, scrub.time)
                visible: amount > 0
                x: scrub.cursorX - width / 2
                y: graph.py(amount) - height / 2
                width: 9
                height: 9
                radius: 5
                color: graph.colors.accent(modelData.label)
                border.color: graph.colors.surface
            }
        }
        Rectangle {
            visible: scrub.containsMouse
            x: scrub.cursorX > scrub.width / 2 ? scrub.cursorX - width - 10 : scrub.cursorX + 10
            y: 1
            width: readout.implicitWidth + 20
            height: readout.implicitHeight + 14
            color: graph.colors.surface
            border.color: graph.colors.line
            radius: 7
            Column {
                id: readout
                anchors.centerIn: parent
                spacing: 2
                Text {
                    font.pixelSize: 11
                    color: graph.colors.soft
                    text: Qt.formatDateTime(new Date(scrub.time * 1000), "ddd d MMM hh:mm")
                          + (scrub.time > graph.summary.checked ? " · Est." : "")
                }
                Repeater {
                    model: scrub.containsMouse ? graph.rows : []
                    Column {
                        id: group
                        required property var modelData
                        component Reading: Text {
                            required property string label
                            required property var points
                            width: 138
                            font.pixelSize: 12
                            text: label
                            Text {
                                anchors.right: parent.right
                                font: parent.font
                                color: parent.color
                                text: Pace.percent(Pace.valueAt(parent.points, scrub.time))
                            }
                        }
                        Reading {
                            label: group.modelData.label
                            points: group.modelData.points
                            font.weight: Font.DemiBold
                            color: graph.colors.accent(label)
                        }
                        Text {
                            readonly property string plan: scrub.time > graph.summary.checked
                                ? Pace.routeAt(group.modelData, scrub.time) : ""
                            visible: !!plan
                            text: "   New chats: " + plan
                            font.pixelSize: 11
                            color: graph.colors.soft
                        }
                        Repeater {
                            model: group.modelData.plans.length > 1 ? group.modelData.plans : []
                            Reading {
                                required property var modelData
                                label: "   " + modelData.plan
                                points: modelData.points
                                color: graph.colors.text
                            }
                        }
                    }
                }
            }
        }
    }
}
