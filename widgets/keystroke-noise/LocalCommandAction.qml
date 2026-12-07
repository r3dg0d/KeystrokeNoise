// SPDX-License-Identifier: MIT
// A short, local CLI operation. Consumers validate their own stdout protocol.
import QtQuick
import Quickshell.Io

Item {
    id: root

    property int startupTimeout: 650
    property int commandTimeout: 2000
    readonly property bool pending: _phase === "starting" || _phase === "running"
    readonly property bool busy: request.running || pending
    readonly property string outcome: _phase
    signal completed(string result, string output)

    property string _phase: "idle"

    function run(argv: list<string>): bool {
        if (busy || argv.length === 0)
            return false;
        _phase = "starting";
        deadline.interval = startupTimeout;
        deadline.restart();
        request.exec(argv);
        return true;
    }

    function complete(result: string, output: string): void {
        deadline.stop();
        _phase = result;
        completed(result, output);
    }

    Timer {
        id: deadline
        onTriggered: {
            const failure = root._phase === "starting" ? "unavailable" : "timed-out";
            const wasRunning = request.running;
            root.complete(failure, "");
            if (wasRunning)
                request.running = false;
        }
    }
    Process {
        id: request
        stdout: StdioCollector { id: response }
        onStarted: {
            if (root._phase !== "starting") {
                request.running = false;
                return;
            }
            root._phase = "running";
            deadline.interval = root.commandTimeout;
            deadline.restart();
        }
        onExited: (code, status) => {
            if (root._phase === "starting")
                root.complete("unavailable", "");
            else if (root._phase === "running")
                root.complete(code === 0 && status === 0 ? "succeeded" : "failed", response.text);
        }
    }
}
