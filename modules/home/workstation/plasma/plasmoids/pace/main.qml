pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.plasmoid
import org.kde.plasma.core as PlasmaCore
import org.kde.plasma.plasma5support as P5Support
import "Pace.js" as Pace

PlasmoidItem {
    id: root
    readonly property bool desktop: Plasmoid.formFactor === PlasmaCore.Types.Planar
    preferredRepresentation: desktop ? fullRepresentation : null
    property var report: null
    property var grant: null
    property var reviewCosts: []
    property int now: Date.now() / 1000
    property bool loading: false
    property bool failed: false
    property string pendingRoute: ""
    property bool routeFailed: false
    readonly property string quotaCommand: 'timeout 55 "$HOME/.nix-profile/bin/host-tools" pace'
    readonly property string creditCommand: 'timeout 30 "$HOME/.local/bin/codexbar" usage --provider claudeplatform --json'
    // The anthropic-grant-fallback OpenCode plugin keeps each model's recent grant turn costs here.
    readonly property string reviewCostsCommand: 'cat "${XDG_STATE_HOME:-$HOME/.local/state}/opencode/anthropic-grant-fallback/costs.json" 2>/dev/null || echo {}'
    readonly property string credit: Pace.grant(grant, now * 1000)
    readonly property var all: failed ? { error: "Usage refresh failed" } : Pace.summary(report, now)
    toolTipMainText: all.error || "Weekly balance"
    toolTipSubText: all.error ? "Open Pace to retry" : all.rows.map(
        p => p.label + "   " + (p.missing ? "—" : Pace.percent(p.left) + "  " + Pace.signed(p.delta)
            + "   ↻ " + Pace.duration(p.reset - now) + " · "
            + Qt.formatDateTime(new Date(p.reset * 1000), "ddd hh:mm"))).join("\n")

    function refresh(cached = false, quotasOnly = false) {
        if (loading || pendingRoute) return
        loading = true
        usage.connectSource(quotaCommand + (cached ? " --cached" : ""))
        if (!desktop && !quotasOnly) {
            usage.connectSource(creditCommand)
            usage.connectSource(reviewCostsCommand)
        }
    }

    function setRoute(mode) {
        if (loading || pendingRoute || !Pace.routes.some(r => r.id === mode)) return
        pendingRoute = mode
        routeFailed = false
        routing.connectSource('timeout 45 "$HOME/.nix-profile/bin/host-tools" cliproxy-route-claude ' + mode)
    }

    P5Support.DataSource {
        id: routing
        engine: "executable"
        connectedSources: []
        onNewData: function(source, data) {
            disconnectSource(source)
            try {
                if (data["exit code"] !== 0) throw new Error("Claude routing update failed")
                const result = JSON.parse(data.stdout)
                if (!result.sync || !Pace.routes.some(r => r.id === result.routing))
                    throw new Error("Claude routing update failed")
                const rows = root.report.accounts.map(a => a.native ? Object.assign({}, a, {priority: result.priority}) : a)
                root.report = Object.assign({}, root.report, {routing: result.routing, sync: result.sync, accounts: rows})
            } catch (e) {
                console.warn("Pace:", e.message, data.stderr)
                root.routeFailed = true
            }
            root.pendingRoute = ""
        }
    }
    P5Support.DataSource {
        id: usage
        engine: "executable"
        connectedSources: []
        onNewData: function(source, data) {
            disconnectSource(source)
            const kind = source === root.creditCommand ? "grant" : source === root.reviewCostsCommand ? "review costs" : "subscriptions"
            try {
                if (data["exit code"] !== 0) throw new Error("exit " + data["exit code"])
                const result = JSON.parse(data.stdout)
                if (kind === "subscriptions") {
                    if (!Array.isArray(result.accounts)) throw new Error("Invalid quota report")
                    root.report = result
                    root.failed = false
                    root.now = Date.now() / 1000
                } else if (kind === "grant") root.grant = result[0]
                else root.reviewCosts = result["claude-opus-5-5"] || []
            } catch (e) {
                console.warn("Pace:", kind, e.message)
                if (kind === "subscriptions") root.failed = true
                else if (kind === "grant") root.grant = null
                else root.reviewCosts = []
            }
            if (kind === "subscriptions") root.loading = false
        }
    }
    Timer { interval: 300000; running: true; repeat: true; triggeredOnStart: true; onTriggered: root.refresh(true) }
    Timer { interval: 30000; running: true; repeat: true; onTriggered: root.now = Date.now() / 1000 }
    // Re-read local priorities and peer changes on open.
    onExpandedChanged: if (root.expanded && !desktop && report) refresh(true, true)

    compactRepresentation: Panel {
        summary: root.all
        onClicked: root.expanded = !root.expanded
    }
    fullRepresentation: desktop ? desktopView : popup
    Component {
        id: desktopView
        Desktop {
            summary: root.all
            now: root.now
            onRefresh: root.refresh()
        }
    }
    Component {
        id: popup
        Dashboard {
            summary: root.all
            report: root.report
            now: root.now
            credit: root.credit
            reviews: Pace.grantReviews(root.credit, root.reviewCosts)
            loading: root.loading
            pendingRoute: root.pendingRoute
            routeFailed: root.routeFailed
            onSelectRoute: mode => root.setRoute(mode)
            onRefresh: root.refresh()
            Layout.minimumWidth: implicitWidth
            Layout.maximumWidth: implicitWidth
            Layout.preferredWidth: implicitWidth
            Layout.minimumHeight: implicitHeight
            Layout.maximumHeight: implicitHeight
            Layout.preferredHeight: implicitHeight
        }
    }
}
