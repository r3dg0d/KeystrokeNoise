# KeystrokeNoise

Subtle mechanical keyboard + mouse click sounds for Linux — **without logging key content**.

Key identities are mapped to a coarse category (`normal` / `space` / `enter` / `modifier` / `mouse-*`) and discarded immediately. Nothing is stored or transmitted.

## Install

### Cargo

```bash
cargo install --path .
# or from a clone:
cargo build --release
install -Dm755 target/release/keystroke-noise ~/.local/bin/keystroke-noise
```

### Nix

```bash
nix build
nix run . -- --help
# binary: ./result/bin/keystroke-noise
# user unit: ./result/lib/systemd/user/keystroke-noise.service
```

### User systemd unit

```bash
mkdir -p ~/.config/systemd/user
cp packaging/keystroke-noise.service ~/.config/systemd/user/
# If the binary is not at ~/.local/bin, edit ExecStart= in the unit.
systemctl --user daemon-reload
```

## Quick start

```bash
keystroke-noise init
keystroke-noise test normal
keystroke-noise test mouse-left
keystroke-noise enable
systemctl --user enable --now keystroke-noise.service
```

Sounds are off for a new configuration. Use `keystroke-noise enable` /
`keystroke-noise disable` for explicit, idempotent controls. Disable releases
input/audio access in a running daemon. To flip the current setting:

```bash
keystroke-noise toggle
```

## Config

`~/.config/keystroke-noise/config.toml`

Sounds live in `~/.config/keystroke-noise/sounds/`. The daemon decodes sounds once when it loads or reloads a bank, so overlapping clicks share the cached samples. If a configured sound cannot be decoded during reload, the existing sounds keep playing. Regenerate packaged defaults:

```bash
python3 scripts/gen-sounds.py
cp assets/*.wav ~/.config/keystroke-noise/sounds/
```

## CLI

```text
keystroke-noise --help
keystroke-noise status --settings-only  # no device probing
keystroke-noise enable | disable
keystroke-noise benchmark --iterations 20000  # synthetic only, no devices
keystroke-noise test <normal|space|enter|modifier|mouse-left|mouse-right|mouse-middle>
```

## Check a sound pack without playing it

Run `keystroke-noise check-sounds` before enabling the daemon or after editing
your sound configuration. This decodes each effective bank using the same rules
as playback. It reports broken primaries, missing sounds, skipped variants,
and mouse fallback; it does not create files, read input events, or open audio.
Use `--strict` to make any warning fail the check. If you want to check packaged
defaults in a fresh profile, run `keystroke-noise init` first.

Each regular clip is limited to 16 MiB encoded and one million decoded samples.
Each bank considers the first 32 matching optional variants in filename order
and holds at most four million decoded samples. Special files such as FIFOs
and devices are rejected, including symlink targets. Existing regular-file
symlinks still work.

## Inspect a saved or candidate profile

```bash
keystroke-noise inspect-profile
keystroke-noise inspect-profile --config ./candidate.toml --strict
```

The report distinguishes saved overrides from defaults and explains the effective
per-category playback levels. It warns about ignored setting names, non-finite
gain values that fall back to defaults, and gain outside the normal range.
`--strict` makes a warning fail the check. Missing saved configuration is shown
as built-in defaults; an explicitly requested candidate must exist.

Inspecting a profile does not activate it, contact a daemon, create files, or
open any WAV, input, or playback device. It shows whether a path override is
set without displaying the actual device or sample path. Use `check-sounds`
separately to verify playable files in the active profile.

## Compare configured sound packs without playback

Run `keystroke-noise sound-manifest > bank-before.toml`, change the clips
you intend to compare, then save a second manifest and run
`keystroke-noise compare-sounds bank-before.toml bank-after.toml`. It reports
changes by category and flags unavailable banks instead of mistaking them for
matching empty categories. An unavailable bank makes comparison fail; use
`--check` to also fail when clips or warning counts differ.
The report lists the effective categories and playback ordering, sample
rates, channels, frames and a decoded-PCM fingerprint. It excludes paths,
filenames, device information, gain settings and the audio itself. Different
file names or metadata can produce the same manifest if the decoded clips
are identical. This fingerprint is for local change detection, not a
cryptographic integrity or provenance check.

The command never opens an input/audio device or modifies the profile.
Failed banks still produce valid TOML with a nonzero exit; add `--strict`
to fail on skipped variants and other warnings too. Use `check-sounds` for
detailed local errors and file paths.

The daemon checks the active profile by path as a fallback to filesystem
notifications, so it can recover if the whole config directory is replaced.
A missing, malformed, oversized (over 64 KiB), or nonregular configuration
keeps input closed. Repair it in place; the daemon does not need a restart.
The check is periodic, not an immediate-mute timing guarantee.

Playback mixes up to 16 overlapping clips. If all voices are active, a new
event is dropped rather than building a delayed queue. A zero-volume event
does not consume a voice, and muting drops the existing playback handles.

## Export a portable muted sound pack

Run `keystroke-noise export-pack /path/to/new-profile/keystroke-noise`.
The parent directory must already exist; choose a new destination. Use a
separate `XDG_CONFIG_HOME=/path/to/new-profile` to inspect the exported
profile, for example with `keystroke-noise check-sounds`. Export never
changes or activates your saved profile or opens input/audio devices.

The new folder contains normalized PCM16 WAV files and a default,
**muted** profile. It includes only the clips accepted by the current
decoder, in their effective order. The export bounds are seven banks of
up to four million samples each (about 56 MB plus WAV headers, with at
most 33 clips per bank). Publishing requires a same-filesystem Linux
no-replace directory rename; the operation fails without overwriting an
existing destination. Skipped variants are not exported.

Original file names, container metadata, device paths, and personal
settings are not copied. The decoded **audio itself** is still present,
may be recognizable, and is not anonymized. Export does not grant any
rights to share the source sounds or their derived WAV copies.

## Stage an exported sound pack without installing it

Use a new, separate config parent you control:

```sh
mkdir -m 700 ./candidate
keystroke-noise stage-pack ./downloaded-pack ./candidate/keystroke-noise
XDG_CONFIG_HOME="$(realpath ./candidate)" keystroke-noise check-sounds --strict
XDG_CONFIG_HOME="$(realpath ./candidate)" keystroke-noise sound-manifest --strict > candidate.toml
keystroke-noise compare-sounds baseline.toml candidate.toml
```

`stage-pack` copies just the canonical PCM16 clips produced by `export-pack`
and creates a fresh **muted** template. It does not read the incoming
`config.toml`, modify the source or active profile, play audio, or contact
a daemon. It requires all seven primary clips, rejects links at the source
directory's final component and at clip/group entries, rejects special
files and gaps in recognized variant names, and applies the export bounds
plus a 2,000,044-byte per-clip limit. Unrecognized entries are ignored.
Choose a trusted destination parent outside the source and active
profile; publication uses the same Linux no-replace rename as export.
Staging validates the format and sizes, not the origin, rights, or
contents of the audio itself. Nothing is installed or activated.

Preview a candidate sound at your own pace without installing the pack:

```sh
keystroke-noise render-pack-preview ./candidate/keystroke-noise normal ./normal-preview.wav
keystroke-noise render-pack-preview ./candidate/keystroke-noise normal ./variant-preview.wav --variant 1
```

The WAV contains three exact copies of the selected PCM16 clip with 150 ms
of silence between them. It does not play sound, read either profile's
settings, or contact the daemon. Choose an unused output in a trusted
directory outside the active profile and the source pack. Clip 0 is the
primary; numbered variants use the portable pack's existing order. The
preview supports mono/stereo at 8–192 kHz and clips up to three seconds. It
is an audition file, not a latency estimate or a simulation of daemon gain,
variation, or overlap. The audio remains recognizable; only share it if
you have the rights.

## Import into an empty profile location

If you have no saved KeystrokeNoise profile, run
`keystroke-noise import-pack ./candidate/keystroke-noise` after staging and
auditioning the candidate. Your configured XDG config parent must already
exist, be trusted and stable, and not itself be a symlink. The command
validates and decodes the canonical clips, then publishes them together
with fresh **muted** defaults. It ignores the incoming settings and does
not open audio or input devices, start a service, or send a reload request.
Use `status --settings-only` and `check-sounds --strict` to inspect the result.
Enabling is a separate action.

Import atomically refuses an existing profile directory, file, or link
(including one created while the pack is being prepared). It does not merge,
replace, or delete profiles, so failed imports need no profile rollback.
If you change your mind before enabling, move the new muted directory out
of the config parent to retain it as a candidate. Do not remove or replace
an existing profile to work around a refusal; use `stage-pack` to keep a
candidate separate. Use a trusted parent that no other user can modify.

## Optional iNiR widget

Copy `widgets/keystroke-noise` into `~/.config/inir/widgets/` and select
`KeystrokeNoise` in a supported panel or desktop slot. It uses the packaged
CLI on PATH (or `KEYSTROKE_NOISE_BIN`) and requires an explicit confirmation
before changing the saved setting. Cancel has initial keyboard focus; Escape
or Enter on Cancel closes the consent window. It never starts services, grants device
access, previews sound, or reads input events. “Configured” does not mean
the daemon is running. See [release notes](RELEASE_NOTES.md).

## Privacy

- Only an enabled daemon, or explicitly requested full status while enabled, opens `/dev/input/event*` (needs `input` group or seat ACL). An explicit named device is preferred over broad permission when available.
- Never logs key codes, characters, or device key names after categorization
- No network; audio stays local (PipeWire / Pulse via rodio)

## License

MIT — see [LICENSE](LICENSE). Mouse click samples under `assets/third_party/` retain their upstream CC0 / attribution notes.
