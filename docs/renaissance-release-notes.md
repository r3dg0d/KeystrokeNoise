# Project Renaissance release notes (unreleased)

## Local sound and profile workflows

- `keystroke-noise check-sounds [--strict]` decodes the sound banks using the
  same rules as playback. It reports missing or broken clips, skipped
  variants, and mouse fallback without playing anything or modifying the
  profile. Use `--strict` to fail the check on warnings as well as errors.
- `keystroke-noise reload-sounds` first validates the saved banks, then
  writes a reload request for an already-running daemon. It does not start
  or unmute the daemon or change the saved settings. If the daemon cannot
  reload the banks, it keeps the previous valid sounds.
- `keystroke-noise inspect-profile [--config FILE] [--strict]` explains
  saved or candidate settings without activating them. It identifies
  defaults, overrides, ignored settings and volume fallbacks, and shows the
  effective playback gain for each category. It does not print configured
  input or sound paths, open sound files, or probe devices. Strict mode fails
  on warnings.

## Verification and limits

The input loop now reuses its poll buffer after the device set fits.
Dropping a disconnected input also keeps the existing device vector.
An offline socket fixture exercised 4,096 polls, plus removal and
reordering, without reallocating the poll buffer. This covers poll
storage and readiness bookkeeping on Linux.

The offline Nix package passed 22 unit tests and nine binary integration tests.
The exact packaged CLI also passed a separate smoke test with synthetic
settings after confirming an isolated network with only loopback, private
runtime and IPC namespaces, and no input or sound device nodes. The candidate
profile stayed unchanged, and no saved configuration was created.

These checks cover local parsing, bank validation, and saved-state behavior.
They do not measure physical input or playback latency or validate a live
daemon, hardware permissions, audio output, or desktop integration. Nothing
has been published from this work.
