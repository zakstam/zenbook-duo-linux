import QtQuick
import QtQuick.Window
import Qt.labs.folderlistmodel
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
    readonly property bool isPower: mode === "power"
    readonly property bool isBattery: mode === "battery"
    readonly property var powerParts: isPower ? value.split("|") : []
    readonly property var batteryParts: isBattery ? value.split("|") : []
    property string powerMode: powerParts.length > 0 ? powerParts[0] : ""
    property bool rawAvailable: powerParts.length > 1 && powerParts[1] === "1"
    property string batteryMode: batteryParts.length > 0 ? batteryParts[0] : ""
    property string batteryLimit: batteryParts.length > 1 ? batteryParts[1] : "100"
    property string batteryLow: batteryParts.length > 2 ? batteryParts[2] : "75"
    property string batteryHold: batteryParts.length > 3 ? batteryParts[3] : "75"
    property string batteryPercent: batteryParts.length > 4 ? batteryParts[4] : "75"
    property bool powerMarkerSeen: false
    readonly property string osdDir: isPower
        ? (powerParts.length > 2 ? powerParts[2] : "")
        : (isBattery ? (batteryParts.length > 5 ? batteryParts[5] : "") : "")

    // The session agent updates one marker file in this directory while the
    // power/battery menu stays open, so repeated presses only change the
    // highlight without restarting the QML window.
    FolderListModel {
        id: powerFiles
        folder: (root.isPower || root.isBattery) && root.osdDir.length > 0 ? "file://" + root.osdDir : ""
        nameFilters: root.isPower ? ["power-*"] : (root.isBattery ? ["battery-*"] : ["__no_osd__"])
        showDirs: false
        showFiles: true
    }

    Timer {
        id: powerWatch
        interval: 30
        repeat: true
        running: root.isPower || root.isBattery
        onTriggered: {
            var file = powerFiles.count > 0 ? powerFiles.get(0, "fileName") : ""
            if (file.length === 0) {
                // FolderListModel may report an empty folder for a few ms
                // before its first scan; only an absent marker after it was
                // seen means the session agent closed the OSD.
                if (root.powerMarkerSeen) {
                    Qt.exit(0)
                }
                return
            }
            root.powerMarkerSeen = true
            var parts = file.split("-")
            if (root.isPower && parts.length >= 3) {
                var mode = parts[1]
                var raw = parts[2] === "1"
                if (mode !== root.powerMode || raw !== root.rawAvailable) {
                    root.powerMode = mode
                    root.rawAvailable = raw
                    powerIdle.restart()
                }
            } else if (root.isBattery && parts.length >= 6) {
                var bmode = parts[1]
                var limit = parts[2]
                var low = parts[3]
                var hold = parts[4]
                var percent = parts[5]
                if (bmode !== root.batteryMode || limit !== root.batteryLimit
                        || low !== root.batteryLow || hold !== root.batteryHold
                        || percent !== root.batteryPercent) {
                    root.batteryMode = bmode
                    root.batteryLimit = limit
                    root.batteryLow = low
                    root.batteryHold = hold
                    root.batteryPercent = percent
                    powerIdle.restart()
                }
            }
        }
    }

    Timer {
        id: powerIdle
        interval: 1500
        running: root.isPower || root.isBattery
        onTriggered: Qt.exit(0)
    }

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
        visible: !root.isToast && !root.isPower && !root.isBattery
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

    // Shift+Super+P selector: four clickable power modes.
    Rectangle {
        visible: root.isPower
        anchors.centerIn: parent
        width: 760
        height: 210
        radius: 20
        color: root.colSurface
        border.width: 1
        border.color: root.colBorder

        Column {
            anchors.centerIn: parent
            spacing: 12

            Text {
                anchors.horizontalCenter: parent.horizontalCenter
                text: "Power mode"
                color: root.colMuted
                font.pixelSize: 12
                font.weight: 500
                font.letterSpacing: 1.4
            }

            Row {
                spacing: 12

                Repeater {
                    model: [
                        { state: "eco", code: 1, title: "Eco", subtitle: "Quiet fan", icon: "leaf" },
                        { state: "equilibrated", code: 2, title: "Equilibrated", subtitle: "Balanced", icon: "balance" },
                        { state: "supremacy", code: 3, title: "Supremacy", subtitle: "Performance", icon: "bolt" },
                        { state: "raw", code: 4, title: "RAW", subtitle: "AC only", icon: "flame" }
                    ]

                    Rectangle {
                        id: powerTile
                        readonly property bool selected: root.powerMode === modelData.state
                        readonly property bool available: modelData.state !== "raw" || root.rawAvailable
                        width: 168
                        height: 136
                        radius: 14
                        opacity: available ? 1 : 0.4
                        color: selected
                            ? root.colAccent
                            : (powerTileMouse.containsMouse && available ? root.colBorder : root.colBackground)
                        border.width: selected ? 2 : 1
                        border.color: selected ? root.colOnAccent : root.colBorder

                        Column {
                            anchors.centerIn: parent
                            spacing: 4

                            Canvas {
                                id: powerIcon
                                anchors.horizontalCenter: parent.horizontalCenter
                                width: 44
                                height: 44
                                property color iconColor: powerTile.selected ? root.colOnAccent : root.colAccent
                                onIconColorChanged: requestPaint()
                                onPaint: {
                                    var ctx = getContext("2d")
                                    ctx.reset()
                                    ctx.strokeStyle = iconColor
                                    ctx.fillStyle = iconColor
                                    ctx.lineWidth = 2.6
                                    ctx.lineCap = "round"
                                    ctx.lineJoin = "round"
                                    var kind = modelData.icon
                                    if (kind === "leaf") {
                                        ctx.beginPath()
                                        ctx.moveTo(8, 38)
                                        ctx.bezierCurveTo(5, 22, 18, 9, 39, 7)
                                        ctx.bezierCurveTo(39, 28, 27, 42, 8, 38)
                                        ctx.stroke()
                                        ctx.beginPath()
                                        ctx.moveTo(9, 38)
                                        ctx.quadraticCurveTo(21, 25, 33, 14)
                                        ctx.stroke()
                                    } else if (kind === "balance") {
                                        ctx.beginPath()
                                        ctx.moveTo(24, 7)
                                        ctx.lineTo(24, 39)
                                        ctx.moveTo(14, 40)
                                        ctx.lineTo(34, 40)
                                        ctx.moveTo(9, 15)
                                        ctx.lineTo(39, 15)
                                        ctx.moveTo(9, 15)
                                        ctx.lineTo(6, 25)
                                        ctx.moveTo(39, 15)
                                        ctx.lineTo(42, 25)
                                        ctx.stroke()
                                        ctx.beginPath()
                                        ctx.arc(10, 25, 5, 0, Math.PI)
                                        ctx.stroke()
                                        ctx.beginPath()
                                        ctx.arc(38, 25, 5, 0, Math.PI)
                                        ctx.stroke()
                                    } else if (kind === "bolt") {
                                        ctx.beginPath()
                                        ctx.moveTo(28, 5)
                                        ctx.lineTo(11, 27)
                                        ctx.lineTo(22, 27)
                                        ctx.lineTo(18, 43)
                                        ctx.lineTo(37, 18)
                                        ctx.lineTo(25, 18)
                                        ctx.closePath()
                                        ctx.fill()
                                    } else {
                                        ctx.beginPath()
                                        ctx.moveTo(25, 4)
                                        ctx.bezierCurveTo(20, 14, 10, 20, 12, 31)
                                        ctx.bezierCurveTo(13, 39, 19, 43, 25, 43)
                                        ctx.bezierCurveTo(33, 43, 38, 37, 37, 29)
                                        ctx.bezierCurveTo(36, 22, 31, 18, 30, 11)
                                        ctx.bezierCurveTo(28, 17, 26, 18, 25, 4)
                                        ctx.closePath()
                                        ctx.stroke()
                                        ctx.beginPath()
                                        ctx.moveTo(25, 26)
                                        ctx.bezierCurveTo(21, 31, 22, 37, 25, 38)
                                        ctx.bezierCurveTo(28, 37, 29, 31, 25, 26)
                                        ctx.stroke()
                                    }
                                }
                            }

                            Text {
                                anchors.horizontalCenter: parent.horizontalCenter
                                text: modelData.title
                                color: powerTile.selected ? root.colOnAccent : root.colForeground
                                font.pixelSize: 15
                                font.weight: powerTile.selected ? 600 : 500
                            }

                            Text {
                                anchors.horizontalCenter: parent.horizontalCenter
                                text: powerTile.available ? modelData.subtitle : "AC only"
                                color: powerTile.selected ? root.colOnAccent : root.colMuted
                                font.pixelSize: 11
                                font.weight: 500
                            }
                        }

                        MouseArea {
                            id: powerTileMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            enabled: powerTile.available
                            onClicked: Qt.exit(modelData.code)
                        }
                    }
                }
            }
        }
    }

    // Shift+Super+B selector: three clickable battery modes.
    Rectangle {
        visible: root.isBattery
        anchors.centerIn: parent
        width: 620
        height: 214
        radius: 20
        color: root.colSurface
        border.width: 1
        border.color: root.colBorder

        Column {
            anchors.centerIn: parent
            spacing: 12

            Text {
                anchors.horizontalCenter: parent.horizontalCenter
                text: "Battery"
                color: root.colMuted
                font.pixelSize: 12
                font.weight: 500
                font.letterSpacing: 1.4
            }

            Row {
                spacing: 14

                Repeater {
                    model: [
                        { state: "normal", code: 1, title: "Normal", subtitle: "Up to 100%", icon: "battery" },
                        { state: "ac_only", code: 2, title: "AC only", subtitle: "", icon: "plug" },
                        { state: "long_session", code: 3, title: "Long session", subtitle: "", icon: "clock" }
                    ]

                    Rectangle {
                        id: batteryTile
                        readonly property bool selected: root.batteryMode === modelData.state
                        readonly property string detail: modelData.state === "ac_only"
                            ? "Hold at " + (selected ? root.batteryHold : root.batteryPercent) + "%"
                            : (modelData.state === "long_session" ? "Limit " + root.batteryLow + "%" : modelData.subtitle)
                        width: 174
                        height: 140
                        radius: 14
                        color: selected
                            ? root.colAccent
                            : (batteryTileMouse.containsMouse ? root.colBorder : root.colBackground)
                        border.width: selected ? 2 : 1
                        border.color: selected ? root.colOnAccent : root.colBorder

                        Column {
                            anchors.centerIn: parent
                            spacing: 4

                            Canvas {
                                anchors.horizontalCenter: parent.horizontalCenter
                                width: 44
                                height: 44
                                property color iconColor: batteryTile.selected ? root.colOnAccent : root.colAccent
                                onIconColorChanged: requestPaint()
                                onPaint: {
                                    var ctx = getContext("2d")
                                    ctx.reset()
                                    ctx.strokeStyle = iconColor
                                    ctx.fillStyle = iconColor
                                    ctx.lineWidth = 2.6
                                    ctx.lineCap = "round"
                                    ctx.lineJoin = "round"
                                    var kind = modelData.icon
                                    if (kind === "battery") {
                                        ctx.strokeRect(6, 14, 28, 20)
                                        ctx.fillRect(34, 19, 4, 10)
                                        ctx.beginPath()
                                        ctx.moveTo(23, 15)
                                        ctx.lineTo(15, 26)
                                        ctx.lineTo(21, 26)
                                        ctx.lineTo(19, 34)
                                        ctx.lineTo(28, 22)
                                        ctx.lineTo(22, 22)
                                        ctx.closePath()
                                        ctx.fill()
                                    } else if (kind === "plug") {
                                        ctx.beginPath()
                                        ctx.moveTo(15, 7)
                                        ctx.lineTo(15, 18)
                                        ctx.moveTo(29, 7)
                                        ctx.lineTo(29, 18)
                                        ctx.moveTo(11, 18)
                                        ctx.lineTo(33, 18)
                                        ctx.lineTo(33, 25)
                                        ctx.bezierCurveTo(33, 33, 11, 33, 11, 25)
                                        ctx.closePath()
                                        ctx.stroke()
                                        ctx.beginPath()
                                        ctx.moveTo(22, 31)
                                        ctx.lineTo(22, 41)
                                        ctx.stroke()
                                    } else {
                                        ctx.beginPath()
                                        ctx.arc(22, 22, 16, 0, 2 * Math.PI)
                                        ctx.stroke()
                                        ctx.beginPath()
                                        ctx.moveTo(22, 11)
                                        ctx.lineTo(22, 22)
                                        ctx.lineTo(31, 25)
                                        ctx.stroke()
                                    }
                                }
                            }

                            Text {
                                anchors.horizontalCenter: parent.horizontalCenter
                                text: modelData.title
                                color: batteryTile.selected ? root.colOnAccent : root.colForeground
                                font.pixelSize: 15
                                font.weight: batteryTile.selected ? 600 : 500
                            }

                            Text {
                                anchors.horizontalCenter: parent.horizontalCenter
                                text: batteryTile.detail
                                color: batteryTile.selected ? root.colOnAccent : root.colMuted
                                font.pixelSize: 11
                                font.weight: 500
                            }
                        }

                        MouseArea {
                            id: batteryTileMouse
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
        running: !root.isPower && !root.isBattery
        onTriggered: Qt.exit(0)
    }
}
