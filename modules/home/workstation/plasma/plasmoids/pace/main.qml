pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.plasmoid
import org.kde.plasma.core as PlasmaCore
import "Pace.js" as Pace
import "shared"

PlasmoidItem {
    id: root
    readonly property bool desktop: Plasmoid.formFactor === PlasmaCore.Types.Planar
    preferredRepresentation: desktop ? fullRepresentation : null
    toolTipMainText: Usage.all.error || "Weekly balance"
    toolTipSubText: Usage.all.local ? "Local · native logins" : Usage.all.error ? "Open Pace to retry" : Usage.all.rows.map(
        p => p.label + "   " + (p.missing ? "—" : Pace.percent(p.left) + "  " + Pace.signed(p.delta)
            + "   ↻ " + Pace.duration(p.reset - Usage.now) + " · "
            + Qt.formatDateTime(new Date(p.reset * 1000), "ddd hh:mm"))).join("\n")
    onExpandedChanged: if (root.expanded && !root.desktop) Usage.refresh(true)

    compactRepresentation: Panel {
        summary: Usage.all
        onClicked: root.expanded = !root.expanded
    }
    fullRepresentation: desktop ? desktopView : popup
    Component {
        id: desktopView
        Desktop {
            summary: Usage.all
            now: Usage.now
            onRefresh: Usage.refresh()
        }
    }
    Component {
        id: popup
        Dashboard {
            summary: Usage.all
            report: Usage.report
            now: Usage.now
            credit: Usage.credit
            reviews: Pace.grantReviews(Usage.report?.grant)
            loading: Usage.loading
            pendingRoute: Usage.pendingRoute
            routeFailed: Usage.routeFailed
            onSelectRoute: mode => Usage.setRoute(mode)
            onRefresh: Usage.refresh()
            Layout.minimumWidth: implicitWidth
            Layout.maximumWidth: implicitWidth
            Layout.preferredWidth: implicitWidth
            Layout.minimumHeight: implicitHeight
            Layout.maximumHeight: implicitHeight
            Layout.preferredHeight: implicitHeight
        }
    }
}
