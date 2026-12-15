import QtQuick

QtObject {
    readonly property SystemPalette system: SystemPalette {}
    property bool dark: system.windowText.hslLightness > 0.5
    readonly property color surface: dark ? "#141d26" : "#f9fbfd"
    readonly property color text: dark ? "#f0f5f8" : "#132433"
    readonly property color soft: dark ? "#b1c2d0" : "#475d70"
    readonly property color line: dark ? "#32414b" : "#d3dfe7"
    readonly property color blue: dark ? "#69b5ff" : "#005fb6"
    readonly property color peach: dark ? "#ffb78d" : "#a3430b"
    readonly property color mint: dark ? "#81e8c7" : "#006f58"
    readonly property color negative: dark ? "#ff9898" : "#b21f3a"
    function provider(name) { return name === "Claude" ? peach : blue }
    function delta(value) { return Math.abs(value) < 1 ? soft : value > 0 ? mint : negative }
}
