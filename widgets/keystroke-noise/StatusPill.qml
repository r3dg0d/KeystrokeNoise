// SPDX-License-Identifier: MIT
// Screen-sized, plain-text status action. Vendored verbatim by widget packages.
import QtQuick
import QtQuick.Controls

Button {
    id: root

    property string statusHelp: ""
    property real minimumPillWidth: 168
    property real maximumPillWidth: 270
    property color foregroundColor: palette.buttonText
    property color accentColor: palette.highlight
    property color surfaceColor: palette.button
    property bool translucent: false
    readonly property bool labelElided: label.truncated

    implicitWidth: Math.min(maximumPillWidth, Math.max(minimumPillWidth,
                                                       label.implicitWidth + leftPadding + rightPadding))
    implicitHeight: 38
    leftPadding: 13
    rightPadding: 13
    hoverEnabled: true
    focusPolicy: Qt.StrongFocus
    Accessible.name: text
    Accessible.description: statusHelp
    ToolTip {
        visible: root.enabled && (root.hovered || root.visualFocus) && root.labelElided
        delay: 600
        contentItem: Text {
            text: root.text
            textFormat: Text.PlainText
            color: root.palette.toolTipText
            wrapMode: Text.WrapAnywhere
            width: Math.min(320, implicitWidth)
        }
    }

    background: Rectangle {
        radius: height / 2
        color: root.translucent
            ? Qt.alpha(root.foregroundColor, root.down ? 0.22 : root.hovered ? 0.14 : 0.08)
            : Qt.rgba(root.surfaceColor.r, root.surfaceColor.g, root.surfaceColor.b, 1)
        border.width: root.visualFocus ? 2 : 1
        border.color: Qt.alpha(root.accentColor,
                               root.visualFocus ? 1 : root.down || root.hovered ? 0.7 : 0.45)
    }
    contentItem: Text {
        id: label
        text: root.text
        textFormat: Text.PlainText
        font: root.font
        color: root.foregroundColor
        opacity: root.enabled ? 1 : 0.65
        horizontalAlignment: Text.AlignHCenter
        verticalAlignment: Text.AlignVCenter
        elide: Text.ElideRight
    }
}
