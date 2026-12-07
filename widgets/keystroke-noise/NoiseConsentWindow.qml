import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// Desktop widgets live on a non-keyboard layer surface. A separate window
// receives compositor focus without changing that entire surface's policy.
ApplicationWindow {
    id: window
    required property bool enableRequested
    required property bool canConfirm
    signal confirmed(bool enabled)

    title: enableRequested ? "Enable typing sounds?" : "Turn typing sounds off?"
    objectName: "keystrokeNoiseConsent"
    width: 430
    height: 272
    minimumWidth: 340
    minimumHeight: 260
    visible: true
    color: "#151923"

    function confirm(): void {
        if (!canConfirm)
            return;
        confirmed(enableRequested);
        close();
    }

    function focusCancel(): void {
        cancelButton.forceActiveFocus(Qt.OtherFocusReason);
    }

    onActiveChanged: if (active) focusCancel()
    Component.onCompleted: Qt.callLater(() => {
        focusCancel();
        requestActivate();
    })

    Shortcut {
        sequence: "Escape"
        context: Qt.WindowShortcut
        autoRepeat: false
        onActivated: window.close()
    }
    Shortcut {
        sequences: ["Return", "Enter"]
        context: Qt.WindowShortcut
        autoRepeat: false
        onActivated: {
            if (confirmButton.activeFocus && window.canConfirm)
                window.confirm();
            else
                window.close();
        }
    }

    ColumnLayout {
        anchors.fill: parent
        anchors.margins: 20
        spacing: 12

        Label {
            Layout.fillWidth: true
            text: window.title
            color: "#f1f4fc"
            font.pixelSize: 19
            font.bold: true
            wrapMode: Text.WordWrap
            Accessible.role: Accessible.Heading
        }
        Label {
            Layout.fillWidth: true
            text: window.enableRequested
                ? "An independently started daemon can read local input events to play sounds. It does not save or send what you type. This does not start a service or grant input access."
                : "A running daemon will close its input and audio devices."
            color: "#d7ddeb"
            wrapMode: Text.WordWrap
        }
        Label {
            Layout.fillWidth: true
            visible: !window.canConfirm
            text: "The preference is being checked or has changed. Cancel and reopen if needed."
            color: "#f5d898"
            wrapMode: Text.WordWrap
        }
        Item { Layout.fillHeight: true }
        RowLayout {
            Layout.alignment: Qt.AlignRight
            spacing: 8
            Button {
                id: cancelButton
                objectName: "keystrokeNoiseConsentCancel"
                text: "Cancel"
                focusPolicy: Qt.StrongFocus
                focus: true
                onClicked: window.close()
            }
            Button {
                id: confirmButton
                objectName: "keystrokeNoiseConsentConfirm"
                enabled: window.canConfirm
                focusPolicy: Qt.StrongFocus
                text: window.enableRequested ? "Enable sounds" : "Turn off sounds"
                onClicked: window.confirm()
            }
        }
    }
}
