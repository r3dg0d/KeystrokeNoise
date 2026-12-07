import QtQuick
import Quickshell

Item {
    id: control
    property bool known: false
    property bool optedIn: false
    readonly property bool busy: request.busy
    property string detail: "Local preference. Activate to review consent."
    readonly property string executable: Quickshell.env("KEYSTROKE_NOISE_BIN") || "keystroke-noise"

    function run(args): void {
        request.run([executable].concat(args));
    }
    function setEnabled(value): void {
        if (known)
            run([value ? "enable" : "disable"]);
    }

    Component.onCompleted: run(["status", "--settings-only"])
    Timer {
        interval: 10000
        repeat: true
        running: true
        onTriggered: control.run(["status", "--settings-only"])
    }
    LocalCommandAction {
        id: request
        commandTimeout: 3000
        onCompleted: (result, output) => {
            const state = /^enabled=(true|false)$/m.exec(output);
            control.known = result === "succeeded" && state !== null;
            control.optedIn = control.known && state[1] === "true";
            switch (result) {
            case "unavailable":
                control.detail = "The KeystrokeNoise CLI did not start. Check its executable path.";
                break;
            case "timed-out":
                control.detail = "The KeystrokeNoise settings check timed out.";
                break;
            default:
                control.detail = control.known ? "Local preference. Activate to review consent."
                    : "Could not read the preference. Run keystroke-noise status --settings-only.";
            }
        }
    }
}
