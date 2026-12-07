import QtQuick
import qs.modules.common

StatusPill {
    id: root
    property string iiSlot: ""
    property string irisSlot: ""
    property var targetScreen
    property bool requestedEnabled: false

    NoiseControl { id: control }

    text: control.busy ? "Checking sounds…" :
        !control.known ? "Typing sounds · unavailable" :
        control.optedIn ? "Typing sounds · configured" : "Typing sounds · off"
    statusHelp: control.detail
    enabled: !control.busy && control.known
    minimumPillWidth: 174
    translucent: Appearance.compositorBlurActive
    foregroundColor: Appearance.colors.colOnLayer1
    accentColor: Appearance.colors.colPrimary
    surfaceColor: Appearance.colors.colLayer1
    font.family: Appearance.font.family.main
    onClicked: {
        if (consent.active) {
            consent.item.requestActivate();
        } else {
            requestedEnabled = !control.optedIn;
            consent.active = true;
        }
    }

    Loader {
        id: consent
        active: false
        sourceComponent: NoiseConsentWindow {
            enableRequested: root.requestedEnabled
            canConfirm: control.known && !control.busy && control.optedIn !== enableRequested
            onConfirmed: value => control.setEnabled(value)
            onClosing: Qt.callLater(() => { consent.active = false })
        }
    }
}
