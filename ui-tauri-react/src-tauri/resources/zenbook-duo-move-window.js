(function () {
    var TARGET_SCREEN = "eDP-2";
    var w = workspace.activeWindow;
    if (!w) return;

    var screens = workspace.screens || [];
    var target = null;
    for (var i = 0; i < screens.length; i++) {
        if (screens[i].name === TARGET_SCREEN) {
            target = screens[i];
            break;
        }
    }
    if (!target) return;

    var current = w.output;
    if (current && current.name === TARGET_SCREEN) return;

    var currentGeometry = current ? current.geometry : { x: 0, y: 0 };
    var targetGeometry = target.geometry;
    var frame = w.frameGeometry;
    var relativeX = frame.x - currentGeometry.x;
    var relativeY = frame.y - currentGeometry.y;

    w.frameGeometry = {
        x: targetGeometry.x + relativeX,
        y: targetGeometry.y + relativeY,
        width: frame.width,
        height: frame.height
    };
})();
