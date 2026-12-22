pragma Singleton
import QtQuick
import org.kde.plasma.plasma5support as P5Support
import "../Pace.js" as Pace

QtObject {
    id: root
    property var report: null
    property int now: Date.now() / 1000
    property bool loading: false
    // Consecutive failed checks. Paces the retries below.
    property int failures: 0
    readonly property bool failed: failures > 0
    property string lastError: ""
    property string pendingRoute: ""
    property bool routeFailed: false
    readonly property string quotaCommand: 'timeout 55 "$HOME/.nix-profile/bin/host-tools" cliproxy pace'
    readonly property string credit: failed ? "" : Pace.grant(report?.grant, now * 1000)
    readonly property int forecastTime: Pace.asOf(report, now)
    // Preview the choice immediately. Clearing pendingRoute after a failed
    // command restores the last confirmed forecast in both applets.
    readonly property var all: failed ? { error: "Not connected", hint: "Waiting for refresh…" } :
        Pace.summary(pendingRoute ? Object.assign({}, report, {routing: pendingRoute}) : report, forecastTime)
    property int lastReportCheck: 0
    property string lastSnapshot: ""
    function refresh(cached = false) {
        const time = Math.floor(Date.now() / 1000)
        if (loading || pendingRoute || (cached && !failed && time - lastReportCheck < 15)) return
        loading = true
        usage.connectSource(quotaCommand)
    }

    function setRoute(mode) {
        if (loading || pendingRoute || report?.gateway !== "Predator" || !Pace.routes.some(r => r.id === mode)) return
        pendingRoute = mode
        routeFailed = false
        routing.connectSource('timeout 45 "$HOME/.nix-profile/bin/host-tools" cliproxy route ' + mode)
    }

    readonly property P5Support.DataSource command: P5Support.DataSource {
        id: routing
        engine: "executable"
        connectedSources: []
        onNewData: function(source, data) {
            disconnectSource(source)
            try {
                if (data["exit code"] !== 0) throw new Error("Claude routing update failed")
                const result = JSON.parse(data.stdout)
                if (result.routing !== root.pendingRoute || !Number.isInteger(result.priority))
                    throw new Error("Claude routing update failed")
                const rows = root.report.accounts.map(a => a.native ? Object.assign({}, a, {priority: result.priority}) : a)
                root.lastSnapshot = ""
                root.report = Object.assign({}, root.report, {routing: result.routing, accounts: rows})
            } catch (e) {
                console.warn("Pace:", e.message, data.stderr)
                root.routeFailed = true
            }
            root.pendingRoute = ""
        }
    }
    readonly property P5Support.DataSource source: P5Support.DataSource {
        id: usage
        engine: "executable"
        connectedSources: []
        onNewData: function(source, data) {
            disconnectSource(source)
            try {
                if (data["exit code"] !== 0) throw new Error("exit " + data["exit code"] + " " + data.stderr.trim())
                root.now = Date.now() / 1000
                if (root.lastSnapshot !== data.stdout) {
                    const result = JSON.parse(data.stdout)
                    if (!Array.isArray(result.accounts)) throw new Error("Invalid quota report")
                    root.report = result
                    if (result.gateway === "Local") root.routeFailed = false
                    root.lastSnapshot = data.stdout
                }
                root.lastReportCheck = root.now
                if (root.failed) console.info("Pace: reconnected after", root.failures, "failed checks")
                root.failures = 0
                root.lastError = ""
            } catch (e) {
                // Log each cause once, not on every retry.
                if (root.lastError !== e.message) console.warn("Pace:", e.message)
                root.lastError = e.message
                root.failures++
            }
            root.loading = false
        }
    }
    // Plasma starts before the network does. Retry after 2 s, doubling to 30 s,
    // rather than leaving the applet empty until the next five-minute check.
    readonly property Timer retry: Timer {
        interval: Math.min(30000, 1000 * 2 ** root.failures)
        running: root.failed && !root.loading
        repeat: true
        onTriggered: root.refresh()
    }
    readonly property Timer clock: Timer {
        interval: 30000
        running: true
        repeat: true
        triggeredOnStart: true
        onTriggered: {
            root.now = Date.now() / 1000
            // A 300 s timer would pause during suspend. Compare wall time instead.
            if (!root.failed && root.now - root.lastReportCheck >= 300) root.refresh()
        }
    }
}
