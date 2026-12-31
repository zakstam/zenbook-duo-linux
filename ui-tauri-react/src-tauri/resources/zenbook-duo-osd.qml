import QtQuick
import QtQuick.Window
import org.kde.layershell 1.0 as LayerShell

Window {
    id: root
    visible: true
    color: "transparent"

    readonly property var cmdArgs: Qt.application.arguments
    readonly property string mode: cmdArgs.length >= 3 ? cmdArgs[cmdArgs.length - 3] : "toast"
    readonly property string value: cmdArgs.length >= 2 ? cmdArgs[cmdArgs.length - 2] : ""
    readonly property var osdPalette: (cmdArgs.length >= 1 ? cmdArgs[cmdArgs.length - 1] : "").split("|")
    readonly property bool isToast: mode === "toast"

    readonly property color colBackground: osdPalette.length > 0 ? osdPalette[0] : "#171821"
    readonly property color colSurface: osdPalette.length > 1 ? osdPalette[1] : "#242531"
    readonly property color colForeground: osdPalette.length > 2 ? osdPalette[2] : "#ececf3"
    readonly property color colMuted: osdPalette.length > 3 ? osdPalette[3] : "#9b9caa"
    readonly property color colAccent: osdPalette.length > 4 ? osdPalette[4] : "#5fd4c8"
    readonly property color colOnAccent: osdPalette.length > 5 ? osdPalette[5] : "#10201e"
    readonly property color colBorder: osdPalette.length > 6 ? osdPalette[6] : "#383a4a"
    readonly property color colDanger: osdPalette.length > 7 ? osdPalette[7] : "#f27474"
    readonly property color colSuccess: osdPalette.length > 8 ? osdPalette[8] : "#6fce8f"

    width: Screen.width
    height: isToast ? 120 : Screen.height

    LayerShell.Window.layer: LayerShell.Window.LayerOverlay
    LayerShell.Window.wantsToBeOnActiveScreen: true
    LayerShell.Window.exclusionZone: -1
    LayerShell.Window.keyboardInteractivity: LayerShell.Window.KeyboardInteractivityNone
    LayerShell.Window.anchors: isToast
        ? (LayerShell.Window.AnchorLeft | LayerShell.Window.AnchorRight | LayerShell.Window.AnchorBottom)
        : (LayerShell.Window.AnchorLeft | LayerShell.Window.AnchorRight | LayerShell.Window.AnchorTop | LayerShell.Window.AnchorBottom)

    MouseArea {
        visible: !root.isToast
        anchors.fill: parent
        onClicked: Qt.exit(0)
    }

    // Super+P selector: three clickable screen layouts.
    Rectangle {
        visible: !root.isToast
        anchors.centerIn: parent
        width: 600
        height: 218
        radius: 20
        color: root.colSurface
        border.width: 1
        border.color: root.colBorder

        Column {
            anchors.centerIn: parent
            spacing: 12

            Text {
                anchors.horizontalCenter: parent.horizontalCenter
                text: "Screens"
                color: root.colMuted
                font.pixelSize: 12
                font.weight: 500
                font.letterSpacing: 1.4
            }

            Row {
                spacing: 14

                Repeater {
                    model: [
                        { state: "top", code: 1, title: "Top only" },
                        { state: "bottom", code: 2, title: "Bottom only" },
                        { state: "both", code: 3, title: "Both" }
                    ]

                    Rectangle {
                        id: tile
                        readonly property bool selected: root.value === modelData.state
                        width: 172
                        height: 140
                        radius: 14
                        color: selected
                            ? root.colAccent
                            : (tileMouse.containsMouse ? root.colBorder : root.colBackground)
                        border.width: selected ? 2 : 1
                        border.color: selected ? root.colOnAccent : root.colBorder

                        Item {
                            anchors.horizontalCenter: parent.horizontalCenter
                            y: 18
                            width: 70
                            height: 66

                            Rectangle {
                                readonly property bool active: modelData.state !== "bottom"
                                width: 70
                                height: 30
                                radius: 4
                                opacity: active ? 1.0 : 0.42
                                color: active
                                    ? (tile.selected ? root.colOnAccent : root.colForeground)
                                    : root.colMuted
                                border.width: 1
                                border.color: root.colBorder
                            }

                            Rectangle {
                                readonly property bool active: modelData.state !== "top"
                                y: 36
                                width: 70
                                height: 30
                                radius: 4
                                opacity: active ? 1.0 : 0.42
                                color: active
                                    ? (tile.selected ? root.colOnAccent : root.colForeground)
                                    : root.colMuted
                                border.width: 1
                                border.color: root.colBorder
                            }
                        }

                        Text {
                            anchors.bottom: parent.bottom
                            anchors.bottomMargin: 12
                            anchors.horizontalCenter: parent.horizontalCenter
                            text: modelData.title
                            color: tile.selected ? root.colOnAccent : root.colForeground
                            font.pixelSize: 14
                            font.weight: tile.selected ? 600 : 400
                        }

                        MouseArea {
                            id: tileMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            onClicked: Qt.exit(modelData.code)
                        }
                    }
                }
            }
        }
    }

    // Touch / secondary-screen toggle toast.
    Rectangle {
        visible: root.isToast
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        anchors.bottomMargin: 40
        width: toastRow.implicitWidth + 48
        height: 56
        radius: 28
        color: root.colSurface
        border.width: 1
        border.color: root.colBorder

        Row {
            id: toastRow
            anchors.centerIn: parent
            spacing: 12

            Rectangle {
                width: 10
                height: 10
                radius: 5
                color: root.value.toLowerCase().indexOf("off") >= 0 ? root.colDanger : root.colSuccess
                anchors.verticalCenter: parent.verticalCenter
            }

            Text {
                text: root.value
                color: root.colForeground
                font.pixelSize: 15
                font.weight: 500
                anchors.verticalCenter: parent.verticalCenter
            }
        }
    }

    Timer {
        interval: root.isToast ? 1900 : (root.mode === "chooser" ? 15000 : 2800)
        running: true
        onTriggered: Qt.exit(0)
    }
}
