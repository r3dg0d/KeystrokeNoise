use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "keystroke-noise-tests-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create isolated profile: {error}"),
            }
        }
    }

    fn cli(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keystroke-noise"))
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .args(args)
            .output()
            .unwrap()
    }

    fn sounds(&self) -> PathBuf {
        self.0.join("config/keystroke-noise/sounds")
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn copy_sample(to: &Path) {
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/normal.wav"),
        to,
    )
    .unwrap();
}

#[test]
fn checking_a_fresh_profile_is_read_only_and_initialized_defaults_pass_strict() {
    let profile = Profile::new();
    let fresh = profile.cli(&["check-sounds"]);
    assert!(!fresh.status.success());
    assert!(stdout(&fresh).contains("0 ready, 7 failed"));
    assert!(!profile.0.join("config").exists());
    assert!(profile.cli(&["init"]).status.success());
    let ready = profile.cli(&["check-sounds", "--strict"]);
    assert!(ready.status.success(), "{}", stdout(&ready));
    assert!(stdout(&ready).contains("7 ready, 0 failed, 0 warning(s)"));
}

#[test]
fn bad_primary_is_fatal_but_skipped_variants_and_fallback_are_reported() {
    let profile = Profile::new();
    assert!(profile.cli(&["init"]).status.success());
    let bank = profile.sounds();
    fs::create_dir(bank.join("mouse")).unwrap();
    copy_sample(&bank.join("mouse/mouse-left-1.wav"));
    fs::write(bank.join("mouse/mouse-left-2.wav"), b"not audio").unwrap();
    fs::remove_file(bank.join("mouse-middle.wav")).unwrap();
    let non_strict = profile.cli(&["check-sounds"]);
    let text = stdout(&non_strict);
    assert!(non_strict.status.success(), "{text}");
    assert!(
        text.contains("mouse-middle: WARNING: using mouse-left fallback variants"),
        "{text}"
    );
    assert!(text.contains("mouse-left-2.wav"), "{text}");
    assert!(!profile.cli(&["check-sounds", "--strict"]).status.success());

    fs::write(bank.join("enter.wav"), b"not audio").unwrap();
    let bad = profile.cli(&["check-sounds"]);
    assert!(!bad.status.success());
    assert!(stdout(&bad).contains("enter: ERROR:"));
    assert!(stdout(&bad).contains("6 ready, 1 failed"));
}

#[test]
fn checks_accept_regular_links_but_reject_fifo_and_oversize_without_opening_audio() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;
    let profile = Profile::new();
    assert!(profile.cli(&["init"]).status.success());
    let bank = profile.sounds();
    let replica = bank.join("replica.wav");
    fs::rename(bank.join("normal.wav"), &replica).unwrap();
    symlink(&replica, bank.join("normal.wav")).unwrap();
    let fifo = bank.join("test-pipe");
    let fifo_name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
    fs::remove_file(bank.join("space.wav")).unwrap();
    symlink(&fifo, bank.join("space.wav")).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(bank.join("enter.wav"))
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();

    let output = profile.cli(&["check-sounds"]);
    let text = stdout(&output);
    assert!(!output.status.success(), "{text}");
    assert!(text.contains("normal: OK"), "{text}");
    assert!(
        text.contains("space: ERROR: sound is not a regular file"),
        "{text}"
    );
    assert!(
        text.contains("enter: ERROR: sound exceeds the 16 MiB file limit"),
        "{text}"
    );
}

#[test]
fn optional_variant_scan_is_capped_and_sorted() {
    let profile = Profile::new();
    assert!(profile.cli(&["init"]).status.success());
    let bank = profile.sounds().join("buckle");
    fs::create_dir(&bank).unwrap();
    // Create the last-sorted corrupt clip first. It must not reach the decoder.
    fs::write(bank.join("normal-99.wav"), b"not audio").unwrap();
    for i in (0..32).rev() {
        copy_sample(&bank.join(format!("normal-{i:02}.wav")));
    }
    let output = profile.cli(&["check-sounds"]);
    let text = stdout(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("only first 32 sorted variants"), "{text}");
    assert!(!text.contains("normal-99.wav"), "{text}");
}

#[test]
fn reload_preflight_replaces_only_the_request_and_preserves_muted_config() {
    use std::os::unix::fs::MetadataExt;
    let profile = Profile::new();
    assert!(profile.cli(&["init"]).status.success());
    let dir = profile.sounds().parent().unwrap().to_owned();
    let config = dir.join("config.toml");
    let initial = fs::read_to_string(&config).unwrap() + "\n# local annotations stay intact\n";
    fs::write(&config, &initial).unwrap();
    let request = dir.join("sound-reload.request");

    for sample in ["normal.wav", "enter.wav"] {
        // Simulate changing a clip beneath the exact same configured filename.
        copy_sample(&profile.sounds().join(sample));
        let output = profile.cli(&["reload-sounds"]);
        assert!(output.status.success(), "{}", stdout(&output));
        assert!(stdout(&output).contains("Sound reload requested"));
        assert_eq!(fs::read_to_string(&config).unwrap(), initial);
        assert_eq!(fs::read(&request).unwrap(), b"reload\n");
    }

    let existing = fs::File::open(&request).unwrap(); // pin the first inode
    assert!(profile.cli(&["reload-sounds"]).status.success());
    let new_inode = fs::metadata(&request).unwrap().ino();
    assert_ne!(existing.metadata().unwrap().ino(), new_inode);

    fs::write(profile.sounds().join("enter.wav"), b"broken same path").unwrap();
    let output = profile.cli(&["reload-sounds"]);
    assert!(!output.status.success());
    assert!(!stdout(&output).contains("Sound reload requested"));
    assert_eq!(fs::metadata(&request).unwrap().ino(), new_inode);
    assert!(stdout(&profile.cli(&["status", "--settings-only"])).contains("enabled=false"));
}

#[test]
fn fresh_seeds_are_owner_writable_but_existing_entries_stay_untouched() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let profile = Profile::new();
    let sounds = profile.sounds();
    fs::create_dir_all(&sounds).unwrap();
    let already_there = sounds.join("enter.wav");
    fs::write(&already_there, b"do not overwrite").unwrap();
    fs::set_permissions(&already_there, fs::Permissions::from_mode(0o400)).unwrap();
    let missing_target = profile.0.join("do-not-create");
    let link = sounds.join("space.wav");
    symlink(&missing_target, &link).unwrap();

    let initialized = profile.cli(&["init"]);
    assert!(initialized.status.success(), "{}", stdout(&initialized));
    let seeded = sounds.join("normal.wav");
    let actual = fs::metadata(&seeded).unwrap();
    assert_eq!(actual.permissions().mode() & 0o777, 0o600);
    fs::write(&seeded, b"edited by the owner").unwrap();

    assert!(profile.cli(&["init"]).status.success());
    assert_eq!(fs::read(&seeded).unwrap(), b"edited by the owner");
    assert_eq!(fs::read(&already_there).unwrap(), b"do not overwrite");
    assert_eq!(
        fs::metadata(&already_there).unwrap().permissions().mode() & 0o777,
        0o400
    );
    assert_eq!(fs::read_link(&link).unwrap(), missing_target);
    assert!(!missing_target.exists());
}

#[test]
fn inspect_candidate_reports_effective_settings_without_activating_or_reading_sounds() {
    let profile = Profile::new();
    let initial = profile.cli(&["inspect-profile", "--strict"]);
    assert!(initial.status.success(), "{}", stdout(&initial));
    assert!(stdout(&initial).contains("built-in defaults (no saved config)"));
    assert!(!profile.0.join("config").exists());

    let candidate = profile.0.join("candidate.toml");
    let text = concat!(
        "enabled = true\n",
        "volume = 0.75\n",
        "normal_volume = 2.0\n",
        "enter_volume = inf\n",
        "mouse_volume = -0.5\n",
        "device = '/private/synthetic-input'\n",
        "normal_sound = '/private/synthetic-sound.wav'\n",
        "enter_sound = 'candidate-enter.wav'\n",
        "mouse_left_sound = ''\n",
        "misspelled_volume = 'private-value'\n",
    );
    fs::write(&candidate, text).unwrap();
    let args = ["inspect-profile", "--config", candidate.to_str().unwrap()];
    let inspected = profile.cli(&args);
    assert!(inspected.status.success(), "{}", stdout(&inspected));
    let report = stdout(&inspected);
    for expected in [
        "candidate (not activated)",
        "enabled: true (profile)",
        "input selection: explicit path (not probed)",
        "normal_sound: profile (absolute path)",
        "enter_sound: profile (relative path)",
        "mouse_left_sound: profile (empty)",
        "enter_volume: 1.000 (default (non-finite override))",
        "effective normal gain: 1.000",
        "effective enter gain: 0.750",
        "effective mouse gain: 0.000",
        "unknown setting ignored by playback: \"misspelled_volume\"",
        "4 warning(s); no sound files or devices were opened",
    ] {
        assert!(report.contains(expected), "missing {expected:?}: {report}");
    }
    for redacted in ["/private", "candidate-enter.wav", "private-value"] {
        assert!(!report.contains(redacted), "{report}");
    }
    assert!(!profile
        .cli(&[args[0], args[1], args[2], "--strict"])
        .status
        .success());
    assert_eq!(fs::read_to_string(&candidate).unwrap(), text);
    assert!(!profile.0.join("config").exists());
}

#[test]
fn inspect_profile_rejects_missing_non_file_large_and_malformed_candidates() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let profile = Profile::new();
    let path = profile.0.join("candidate.toml");
    let run = || profile.cli(&["inspect-profile", "--config", path.to_str().unwrap()]);
    assert!(!run().status.success());

    let pipe = CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    let fifo = run();
    assert!(!fifo.status.success());
    assert!(String::from_utf8_lossy(&fifo.stderr).contains("not a regular file"));
    fs::remove_file(&path).unwrap();

    fs::File::create(&path).unwrap().set_len(65537).unwrap();
    let large = run();
    assert!(!large.status.success());
    assert!(String::from_utf8_lossy(&large.stderr).contains("64 KiB limit"));

    fs::write(&path, "enabled = 'private-value'\n").unwrap();
    let wrong_type = run();
    let error = String::from_utf8_lossy(&wrong_type.stderr);
    assert!(!wrong_type.status.success());
    assert!(error.contains("invalid profile TOML or setting type"));
    assert!(!error.contains("private-value"));
    assert!(!profile.0.join("config").exists());
}

#[test]
fn inspect_saved_profile_is_read_only_and_uses_default_sources() {
    let profile = Profile::new();
    let conf = profile.0.join("config/keystroke-noise/config.toml");
    fs::create_dir_all(conf.parent().unwrap()).unwrap();
    fs::write(&conf, "enabled = false\nvolume = 0.5\n").unwrap();
    let checked = profile.cli(&["inspect-profile", "--strict"]);
    assert!(checked.status.success(), "{}", stdout(&checked));
    let report = stdout(&checked);
    assert!(report.contains("saved settings (not daemon status)"));
    assert!(report.contains("volume: 0.500 (profile)"));
    assert!(report.contains("normal_volume: 1.000 (default)"));
    assert!(report.contains("effective mouse gain: 0.425"));
    assert_eq!(
        fs::read_to_string(&conf).unwrap(),
        "enabled = false\nvolume = 0.5\n"
    );
    assert!(!profile.sounds().exists());
}

fn synthetic_wav(sample: i16) -> Vec<u8> {
    // Two identical mono frames at 8000 Hz. Fixed byte count while PCM varies.
    let mut bytes = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x04\0\0\0".to_vec();
    bytes.extend(sample.to_le_bytes());
    bytes.extend(sample.to_le_bytes());
    bytes
}

#[test]
fn sound_manifest_is_stable_across_private_paths_and_detects_same_length_edits() {
    let a = Profile::new();
    let b = Profile::new();
    assert!(a.cli(&["init"]).status.success());
    assert!(b.cli(&["init"]).status.success());
    let secret_clip = b.sounds().join("private-local-reference.wav");
    let b_cfg = b.sounds().parent().unwrap().join("config.toml");
    let config = fs::read_to_string(&b_cfg).unwrap().replace(
        "normal_sound = \"normal.wav\"",
        "normal_sound = \"private-local-reference.wav\"",
    );
    fs::write(&b_cfg, config.as_bytes()).unwrap();
    fs::write(a.sounds().join("normal.wav"), synthetic_wav(120)).unwrap();
    fs::write(&secret_clip, synthetic_wav(120)).unwrap();
    let first = a.cli(&["sound-manifest", "--strict"]);
    let second = b.cli(&["sound-manifest", "--strict"]);
    assert!(first.status.success(), "{}", stdout(&first));
    assert!(second.status.success(), "{}", stdout(&second));
    assert_eq!(first.stdout, second.stdout);
    assert_eq!(first.stdout, b.cli(&["sound-manifest"]).stdout);
    assert!(!stdout(&first).contains("private-local-reference.wav"));
    assert!(!stdout(&first).contains(b.0.to_str().unwrap()));

    let first_values: toml::Value = toml::from_str(&stdout(&first)).unwrap();
    assert_eq!(first_values["schema_version"].as_integer(), Some(1));
    assert_eq!(first_values["ready_banks"].as_integer(), Some(7));
    assert_eq!(
        first_values["banks"][0]["category"].as_str(),
        Some("normal")
    );
    assert_eq!(
        first_values["banks"][0]["clips"][0]["frames"].as_integer(),
        Some(2)
    );
    assert_eq!(
        first_values["banks"][0]["clips"][0]["sample_rate_hz"].as_integer(),
        Some(8000)
    );

    fs::write(&secret_clip, synthetic_wav(-120)).unwrap();
    let changed = b.cli(&["sound-manifest", "--strict"]);
    assert!(changed.status.success());
    let changed_values: toml::Value = toml::from_str(&stdout(&changed)).unwrap();
    assert_ne!(
        first_values["banks"][0]["clips"][0]["fingerprint"],
        changed_values["banks"][0]["clips"][0]["fingerprint"]
    );
    assert_eq!(first_values["banks"][1], changed_values["banks"][1]);
    assert_eq!(fs::read(&b_cfg).unwrap(), config.as_bytes());
}

#[test]
fn sound_manifest_emits_valid_partial_report_and_preserves_strict_exit_behavior() {
    let profile = Profile::new();
    let fresh = profile.cli(&["sound-manifest"]);
    assert!(!fresh.status.success());
    let report: toml::Value = toml::from_str(&stdout(&fresh)).unwrap();
    assert_eq!(report["failed_banks"].as_integer(), Some(7));
    assert!(!profile.0.join("config").exists());

    assert!(profile.cli(&["init"]).status.success());
    let folder = profile.sounds().join("buckle");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("normal-hidden-name.wav"), b"not a WAV").unwrap();
    let normal = profile.cli(&["sound-manifest"]);
    assert!(normal.status.success());
    let strict = profile.cli(&["sound-manifest", "--strict"]);
    assert!(!strict.status.success());
    assert_eq!(normal.stdout, strict.stdout);
    assert!(!stdout(&strict).contains("hidden-name"));
    let report: toml::Value = toml::from_str(&stdout(&strict)).unwrap();
    assert_eq!(report["warnings"].as_integer(), Some(1));
    assert_eq!(report["banks"][0]["ready"].as_bool(), Some(true));
}

#[test]
fn compare_sounds_reports_ordered_differences_without_paths_or_saved_config() {
    let source = Profile::new();
    let reader = Profile::new();
    assert!(source.cli(&["init"]).status.success());
    let before_path = reader.0.join("private-before.toml");
    let after_path = reader.0.join("private-after.toml");
    fs::write(source.sounds().join("normal.wav"), synthetic_wav(100)).unwrap();
    fs::write(&before_path, source.cli(&["sound-manifest"]).stdout).unwrap();
    fs::write(source.sounds().join("normal.wav"), synthetic_wav(-100)).unwrap();
    fs::write(&after_path, source.cli(&["sound-manifest"]).stdout).unwrap();
    let before = before_path.to_str().unwrap();
    let after = after_path.to_str().unwrap();

    assert!(reader
        .cli(&["compare-sounds", before, before, "--check"])
        .status
        .success());
    let changed = reader.cli(&["compare-sounds", before, after]);
    assert!(changed.status.success(), "{}", stdout(&changed));
    assert!(stdout(&changed).starts_with("normal: changed (clips 1 -> 1; warnings 0 -> 0)"));
    assert!(stdout(&changed).contains("sound comparison: 1 changed, 6 unchanged, 0 unavailable"));
    assert!(!stdout(&changed).contains("private-"));
    let strict = reader.cli(&["compare-sounds", before, after, "--check"]);
    assert!(!strict.status.success());
    assert_eq!(changed.stdout, strict.stdout);
    assert!(!reader.0.join("config").exists());
}

#[test]
fn compare_sounds_rejects_malformed_documents_and_unavailable_banks() {
    let profile = Profile::new();
    let before_path = profile.0.join("private-before.toml");
    let after_path = profile.0.join("private-after.toml");
    fs::write(&before_path, profile.cli(&["sound-manifest"]).stdout).unwrap();
    let before = before_path.to_str().unwrap();
    let incomplete = profile.cli(&["compare-sounds", before, before]);
    assert!(!incomplete.status.success());
    assert!(stdout(&incomplete).contains("sound comparison: 0 changed, 0 unchanged, 7 unavailable"));

    for bad in [
        "hidden_secret = \"must-not-echo\"",
        &fs::read_to_string(&before_path)
            .unwrap()
            .replace("failed_banks = 7", "failed_banks = 0"),
        &fs::read_to_string(&before_path)
            .unwrap()
            .replace("schema_version = 1", "schema_version = 99"),
    ] {
        fs::write(&after_path, bad).unwrap();
        let result = profile.cli(&["compare-sounds", before, after_path.to_str().unwrap()]);
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        let msg = String::from_utf8(result.stderr).unwrap();
        assert!(msg.contains("after manifest"), "{msg}");
        assert!(
            !msg.contains("private-after") && !msg.contains("must-not-echo"),
            "{msg}"
        );
    }

    fs::write(&after_path, vec![b'x'; 128 * 1024 + 1]).unwrap();
    let result = profile.cli(&["compare-sounds", before, after_path.to_str().unwrap()]);
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)
        .unwrap()
        .contains("up to 128 KiB"));

    use std::os::unix::ffi::OsStrExt;
    let fifo = profile.0.join("fake-manifest-pipe");
    let fifo_name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
    let result = profile.cli(&["compare-sounds", before, fifo.to_str().unwrap()]);
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)
        .unwrap()
        .contains("readable regular file"));
}

#[test]
fn export_pack_round_trips_effective_samples_and_omits_local_settings() {
    let source = Profile::new();
    let target = Profile::new();
    assert!(source.cli(&["init"]).status.success());
    let bank = source.sounds();
    fs::write(bank.join("private-name.wav"), synthetic_wav(-120)).unwrap();
    let source_cfg = bank.parent().unwrap().join("config.toml");
    let cfg = fs::read_to_string(&source_cfg)
        .unwrap()
        .replace(
            "normal_sound = \"normal.wav\"",
            "normal_sound = \"private-name.wav\"",
        )
        .replace("enabled = false", "enabled = true")
        .replace("device = \"\"", "device = \"/dev/input/private-fixture\"");
    fs::write(&source_cfg, &cfg).unwrap();
    fs::create_dir(bank.join("buckle")).unwrap();
    fs::write(
        bank.join("buckle/normal-custom-first.wav"),
        synthetic_wav(i16::MIN),
    )
    .unwrap();
    fs::write(
        bank.join("buckle/normal-custom-last.wav"),
        synthetic_wav(i16::MAX),
    )
    .unwrap();

    let before = source.cli(&["sound-manifest", "--strict"]);
    assert!(before.status.success(), "{}", stdout(&before));
    let dest = target.sounds().parent().unwrap().to_owned();
    fs::create_dir(dest.parent().unwrap()).unwrap();
    let export = source.cli(&["export-pack", dest.to_str().unwrap()]);
    assert!(
        export.status.success(),
        "{} {}",
        stdout(&export),
        String::from_utf8_lossy(&export.stderr)
    );
    assert_eq!(fs::read_to_string(&source_cfg).unwrap(), cfg);
    let ported = fs::read_to_string(dest.join("config.toml")).unwrap();
    assert!(ported.contains("enabled = false") && ported.contains("device = \"\""));
    assert!(!ported.contains("private"));
    assert!(!dest.join("sounds/private-name.wav").exists());
    let after = target.cli(&["sound-manifest", "--strict"]);
    assert!(after.status.success(), "{}", stdout(&after));
    assert_eq!(before.stdout, after.stdout);
}

#[test]
fn failed_or_repeated_export_does_not_publish_or_replace_any_pack() {
    let source = Profile::new();
    let target = Profile::new();
    assert!(source.cli(&["init"]).status.success());
    let dest = target.0.join("new-pack");
    fs::write(source.sounds().join("enter.wav"), b"broken clip").unwrap();
    let result = source.cli(&["export-pack", dest.to_str().unwrap()]);
    assert!(!result.status.success());
    assert!(!dest.exists());
    assert_eq!(fs::read_dir(&target.0).unwrap().count(), 0);
    fs::write(source.sounds().join("enter.wav"), synthetic_wav(420)).unwrap();
    assert!(source
        .cli(&["export-pack", dest.to_str().unwrap()])
        .status
        .success());
    let marker = dest.join("keep.txt");
    fs::write(&marker, b"owns this path").unwrap();
    assert!(!source
        .cli(&["export-pack", dest.to_str().unwrap()])
        .status
        .success());
    assert_eq!(fs::read(&marker).unwrap(), b"owns this path");
    assert_eq!(fs::read_dir(&target.0).unwrap().count(), 1);
}

#[test]
fn staging_rebuilds_muted_profile_without_reading_source_config_or_active_config() {
    use std::os::unix::fs::symlink;
    let active = Profile::new();
    let staged = Profile::new();
    assert!(active.cli(&["init"]).status.success());
    let variants = active.sounds().join("buckle");
    fs::create_dir(&variants).unwrap();
    fs::write(variants.join("normal-custom.wav"), synthetic_wav(-115)).unwrap();
    let original = active.cli(&["sound-manifest", "--strict"]);
    assert!(original.status.success());
    let source = active.0.join("download");
    assert!(active
        .cli(&["export-pack", source.to_str().unwrap()])
        .status
        .success());
    let incoming_config = source.join("config.toml");
    fs::remove_file(&incoming_config).unwrap();
    symlink(source.join("sounds"), &incoming_config).unwrap();
    fs::write(source.join("sounds/private-extra.wav"), b"do not copy").unwrap();
    let saved_config = active.sounds().parent().unwrap().join("config.toml");
    fs::write(&saved_config, b"intentionally invalid active config").unwrap();
    let dest = staged.sounds().parent().unwrap().to_owned();
    fs::create_dir(dest.parent().unwrap()).unwrap();
    let args = [
        "stage-pack",
        source.to_str().unwrap(),
        dest.to_str().unwrap(),
    ];
    let result = active.cli(&args);
    assert!(result.status.success(), "{:?}", result);
    assert!(stdout(&result).contains("no profile was activated"));
    assert_eq!(
        fs::read(&saved_config).unwrap(),
        b"intentionally invalid active config"
    );
    assert!(incoming_config.is_symlink());
    assert!(!dest.join("sounds/private-extra.wav").exists());
    let output_config = fs::read_to_string(dest.join("config.toml")).unwrap();
    assert!(output_config.contains("enabled = false") && output_config.contains("device = \"\""));
    assert_eq!(
        staged.cli(&["sound-manifest", "--strict"]).stdout,
        original.stdout
    );
    assert!(!active.cli(&args).status.success());
    assert_eq!(
        fs::read_to_string(dest.join("config.toml")).unwrap(),
        output_config
    );
}

#[test]
fn stage_pack_rejects_noncanonical_unbounded_and_unsafe_paths_without_publication() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;
    let profile = Profile::new();
    assert!(profile.cli(&["init"]).status.success());
    let source = profile.0.join("download");
    assert!(profile
        .cli(&["export-pack", source.to_str().unwrap()])
        .status
        .success());
    let dest = profile.0.join("ready");
    let run = |from: &Path, to: &Path| {
        profile.cli(&["stage-pack", from.to_str().unwrap(), to.to_str().unwrap()])
    };
    let failed = |result: Output, error: &str| {
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(error),
            "{:?}",
            result
        );
        assert!(!dest.exists());
        assert!(!fs::read_dir(&profile.0).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".keystroke-noise-pack")));
    };
    failed(
        run(&source, &source.join("child")),
        "outside the source pack",
    );
    failed(
        run(&source, &profile.sounds().join("child")),
        "outside the active profile",
    );
    failed(
        run(profile.sounds().parent().unwrap(), &dest),
        "source must be outside",
    );
    let link = profile.0.join("link");
    symlink(&source, &link).unwrap();
    failed(run(&link.join("."), &dest), "no symlinks");
    fs::remove_file(link).unwrap();
    let clip = source.join("sounds/enter.wav");
    let bytes = fs::read(&clip).unwrap();
    fs::remove_file(&clip).unwrap();
    symlink(source.join("sounds/normal.wav"), &clip).unwrap();
    failed(run(&source, &dest), "not a regular file");
    fs::remove_file(&clip).unwrap();
    let fifo = std::ffi::CString::new(clip.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    failed(run(&source, &dest), "not a regular file");
    fs::remove_file(&clip).unwrap();
    fs::write(&clip, vec![0; 2_000_045]).unwrap();
    failed(run(&source, &dest), "file limit");
    let mut junk = bytes.clone();
    junk.push(0);
    fs::write(&clip, junk).unwrap();
    failed(run(&source, &dest), "not canonical");
    fs::write(&clip, &bytes).unwrap();
    let variant = source.join("sounds/buckle/enter-02.wav");
    fs::create_dir_all(variant.parent().unwrap()).unwrap();
    fs::write(variant, bytes).unwrap();
    failed(run(&source, &dest), "non-contiguous variants");
}

#[test]
fn pack_preview_writes_exact_selected_variant_and_silence_without_saved_settings() {
    let profile = Profile::new();
    let pack = profile.0.join("candidate");
    let sounds = pack.join("sounds/buckle");
    fs::create_dir_all(&sounds).unwrap();
    fs::write(pack.join("config.toml"), b"not TOML and must not be read").unwrap();
    let source = synthetic_wav(-111);
    fs::write(sounds.join("normal-01.wav"), &source).unwrap();
    fs::write(pack.join("sounds/normal.wav"), synthetic_wav(22)).unwrap();
    let dest = profile.0.join("preview.wav");
    let args = [
        "render-pack-preview",
        pack.to_str().unwrap(),
        "normal",
        dest.to_str().unwrap(),
        "--variant",
        "1",
    ];
    let result = profile.cli(&args);
    assert!(result.status.success(), "{result:?}");
    assert!(stdout(&result).contains("no audio was played"));
    let raw = fs::read(&dest).unwrap();
    let mut expected = Vec::new();
    for i in 0..3 {
        if i > 0 {
            expected.extend(vec![0; 2400]); // 150 ms at 8000 Hz, one channel, 16-bit.
        }
        expected.extend(&source[44..]);
    }
    assert_eq!(&raw[44..], expected);
    assert_eq!(
        u32::from_le_bytes(raw[40..44].try_into().unwrap()) as usize,
        expected.len()
    );
    assert_eq!(
        u32::from_le_bytes(raw[4..8].try_into().unwrap()) as usize,
        raw.len() - 8
    );
    assert_eq!(fs::read(sounds.join("normal-01.wav")).unwrap(), source);
    assert!(!profile.0.join("config").exists());
    assert!(!profile.cli(&args).status.success());
    assert_eq!(fs::read(&dest).unwrap(), raw);
}

#[test]
fn pack_preview_rejects_symlink_and_unsafe_output_paths() {
    let profile = Profile::new();
    let source = profile.0.join("candidate");
    fs::create_dir_all(source.join("sounds")).unwrap();
    let actual = profile.0.join("elsewhere.wav");
    fs::write(&actual, synthetic_wav(1)).unwrap();
    let clip = source.join("sounds/normal.wav");
    std::os::unix::fs::symlink(&actual, &clip).unwrap();
    let dest = profile.0.join("preview.wav");
    let run = |dest: &Path| {
        profile.cli(&[
            "render-pack-preview",
            source.to_str().unwrap(),
            "normal",
            dest.to_str().unwrap(),
        ])
    };
    assert!(!run(&dest).status.success() && !dest.exists());
    fs::remove_file(&clip).unwrap();
    fs::write(&clip, synthetic_wav(1)).unwrap();
    assert!(!run(&source.join("preview.wav")).status.success());
    fs::create_dir_all(profile.sounds()).unwrap();
    assert!(!run(&profile.sounds().join("preview.wav")).status.success());
    assert!(!run(&profile.0.join("preview.txt")).status.success());
}

#[test]
fn import_creates_a_strictly_readable_muted_profile_and_never_merges() {
    use std::os::unix::fs::symlink;
    let origin = Profile::new();
    assert!(origin.cli(&["init"]).status.success());
    let pack = origin.0.join("candidate");
    assert!(origin
        .cli(&["export-pack", pack.to_str().unwrap()])
        .status
        .success());
    let settings = pack.join("config.toml");
    fs::remove_file(&settings).unwrap();
    symlink("missing-and-never-read", &settings).unwrap();
    let profile = Profile::new();
    let parent = profile.0.join("config");
    let active = parent.join("keystroke-noise");
    let request = ["import-pack", pack.to_str().unwrap()];
    assert!(!profile.cli(&request).status.success()); // missing config parent
    assert!(!parent.exists());
    let actual_parent = profile.0.join("actual-parent");
    fs::create_dir(&actual_parent).unwrap();
    symlink(&actual_parent, &parent).unwrap();
    assert!(!profile.cli(&request).status.success()); // final parent symlink
    assert!(!actual_parent.join("keystroke-noise").exists());
    fs::remove_file(&parent).unwrap();
    fs::create_dir(&parent).unwrap();

    let bad_clip = pack.join("sounds/mouse-right.wav");
    let good_bytes = fs::read(&bad_clip).unwrap();
    fs::write(&bad_clip, b"not audio").unwrap();
    assert!(!profile.cli(&request).status.success());
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
    fs::write(&bad_clip, &good_bytes).unwrap();

    symlink("missing", &active).unwrap();
    assert!(!profile.cli(&request).status.success());
    assert_eq!(fs::read_link(&active).unwrap(), Path::new("missing"));
    fs::remove_file(&active).unwrap();
    let result = profile.cli(&request);
    assert!(result.status.success(), "{result:?}");
    let status = profile.cli(&["status", "--settings-only"]);
    assert!(status.status.success());
    assert!(stdout(&status).lines().any(|line| line == "enabled=false"));
    assert!(profile.cli(&["check-sounds", "--strict"]).status.success());
    assert_eq!(
        fs::read(profile.sounds().join("mouse-right.wav")).unwrap(),
        good_bytes
    );
    assert!(!active.join("sound-reload.request").exists());
    let config = active.join("config.toml");
    let mut custom = fs::read(&config).unwrap();
    custom.extend(b"\n# retain this line\n");
    fs::write(&config, &custom).unwrap();
    assert!(!profile.cli(&request).status.success());
    assert_eq!(fs::read(&config).unwrap(), custom);
    assert_eq!(
        fs::read_link(&settings).unwrap(),
        Path::new("missing-and-never-read")
    );
}
