# Next release

- New configs start with typing and mouse sounds disabled. Existing configs keep their explicit preference. Set `keystroke-noise enable` to opt in or `keystroke-noise disable` to close input and audio devices. Neither command starts services.
- The daemon stays idle while muted, drops input/audio handles when muted, and fails closed on malformed live config. A valid config can enable it again. No key codes, device activity, or typed characters go to the widget.
- `status --settings-only` never opens input devices or creates config. The opt-in iNiR widget uses it and runs only explicit enable/disable controls.
- PCM is decoded once and shared across overlapping sounds. The daemon rejects clips over one million decoded samples. Invalid sound-bank changes preserve the active bank.
- `benchmark` compares audio preparation for a synthetic mouse press; its numbers do not include device polling, the audio mixer, or acoustic output.

## Validation and rollback

Run `nix build` and then `scripts/smoke-isolated.sh ./result/bin/keystroke-noise`. The smoke isolates config and does not open the system's input devices or audio; its daemon check requires bubblewrap. Run `scripts/smoke-widget.sh ./result/bin/keystroke-noise` to exercise the optional widget controller offscreen with temporary settings. Installing the widget does not start the daemon.

To stop sounds and input access, use `keystroke-noise disable`; to remove the daemon entirely, stop and disable the user unit. Remove only the optional KeystrokeNoise widget directory and its slot entry to undo UI integration. Keep configuration and sounds unless you deliberately want to delete them.
