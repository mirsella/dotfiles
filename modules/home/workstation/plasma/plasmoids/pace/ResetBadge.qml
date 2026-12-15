import QtQuick

Rectangle {
    id: badge
    required property int number
    required property string provider
    required property PaceColors colors
    implicitWidth: 18
    implicitHeight: implicitWidth
    radius: width / 2
    color: colors.provider(provider)
    border.color: colors.surface
    border.width: 1
    Text {
        id: digit
        text: badge.number
        font.bold: true
        font.pixelSize: Math.round(badge.width * 0.58)
        color: badge.colors.surface
        // Center the visible glyph, excluding the font's unused descender.
        x: Math.round((badge.width - metrics.tightBoundingRect.width) / 2 - metrics.tightBoundingRect.x)
        y: Math.round((badge.height - metrics.tightBoundingRect.height) / 2 - metrics.tightBoundingRect.y - baselineOffset)
    }
    TextMetrics { id: metrics; font: digit.font; text: digit.text }
}
