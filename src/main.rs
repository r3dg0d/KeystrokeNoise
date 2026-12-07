mod audio;
mod config;
mod input;
mod profile;

use anyhow::{Context, Result};
use audio::AudioEngine;
use clap::{Parser, Subcommand};
use config::{Category, Config};
use evdev::Device;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(
    name = "keystroke-noise",
    version,
    about = "Mechanical key/mouse sounds without keylogging",
    long_about = "Subtle mechanical keyboard and mouse click sounds for Linux.\n\nKey identities are mapped to a coarse category (normal / space / enter / modifier / mouse-*) and discarded immediately. Nothing is stored or transmitted.\n\nNeeds read access to /dev/input/event* (input group or seat ACL). Uses PipeWire/Pulse via rodio."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Run the sound daemon (default when no subcommand)
    Daemon,
    /// Toggle enabled in config and print ON/OFF (also notify-send)
    Toggle,
    /// Play one sample: normal|space|enter|modifier|mouse-left|mouse-right|mouse-middle
    Test {
        /// Sound category to play once
        category: String,
    },
    /// Write default config + seed sounds under ~/.config/keystroke-noise/
    Init,
    /// Show enabled flag, devices, and config path
    Status {
        /// Only report stored settings; do not probe input devices
        #[arg(long)]
        settings_only: bool,
    },
    /// Enable the daemon in config; does not start services
    Enable,
    /// Mute and release input devices; does not stop or start services
    Disable,
    /// Decode-check configured sound banks without playing sound or probing devices
    CheckSounds {
        /// Report warnings (e.g. skipped variants) as a failed check
        #[arg(long)]
        strict: bool,
    },
    /// Emit deterministic path-free TOML about decoded sound banks; never plays them
    SoundManifest {
        /// Return failure on warnings as well as invalid banks
        #[arg(long)]
        strict: bool,
    },
    /// Compare exported sound manifests without reading sound files or settings
    CompareSounds {
        /// Earlier manifest from sound-manifest
        before: PathBuf,
        /// Later manifest from sound-manifest
        after: PathBuf,
        /// Return failure if any category differs
        #[arg(long)]
        check: bool,
    },
    /// Export effective clips and a muted template to a new directory, without playback
    ExportPack {
        /// New directory, normally named keystroke-noise for an isolated XDG profile
        destination: PathBuf,
    },
    /// Validate and stage an exported pack into a separate muted profile; never activates it
    StagePack {
        /// Directory from export-pack; the incoming config.toml is never read
        source: PathBuf,
        /// New directory outside both the source pack and active profile
        destination: PathBuf,
    },
    /// Import a portable pack as the first saved profile, muted; never replaces or starts anything
    ImportPack {
        /// Directory from export-pack or stage-pack; incoming settings are never read
        source: PathBuf,
    },
    /// Render a selected portable pack clip as a WAV audition without playing or activating it
    RenderPackPreview {
        source: PathBuf,
        category: String,
        output: PathBuf,
        /// 0 selects the primary clip; 1–32 select exported variants
        #[arg(long, default_value_t = 0)]
        variant: usize,
    },
    /// Explain saved or candidate configuration without accessing input or audio
    InspectProfile {
        /// Read a candidate file instead of the saved profile, without activating it
        #[arg(long)]
        config: Option<PathBuf>,
        /// Return a failure if the profile contains ignored or unusual settings
        #[arg(long)]
        strict: bool,
    },
    /// Validate sounds and request a running daemon to refresh them; never starts or unmutes it
    ReloadSounds,
    /// Benchmark preparation with synthetic events; never opens input or audio devices
    Benchmark {
        #[arg(long, default_value_t = 20000)]
        iterations: usize,
    },
}

fn notify_toggle(on: bool) {
    let msg = if on {
        "KeystrokeNoise: ON"
    } else {
        "KeystrokeNoise: OFF"
    };
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "KeystrokeNoise", "-t", "2000", msg])
        .status();
    println!("{msg}");
}

fn ensure_default_sounds() -> Result<()> {
    let assets = Config::assets_dir();
    std::fs::create_dir_all(&assets)?;
    let exe = std::env::current_exe().unwrap_or_default();
    let candidates = [
        exe.parent()
            .map(|p| p.join("../share/keystroke-noise/sounds"))
            .unwrap_or_default(),
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets"),
    ];
    for name in Config::packaged_primary_sounds() {
        let dest = assets.join(name);
        if dest.symlink_metadata().is_ok() {
            continue;
        }
        for root in &candidates {
            let src = root.join(name);
            if src.exists() {
                let bytes = std::fs::read(&src)
                    .with_context(|| format!("read bundled sound {}", src.display()))?;
                Config::seed_sound(&dest, &bytes)?;
                break;
            }
        }
    }
    Ok(())
}

/// Open the current device selection and append nodes that are not already held.
/// Same path the periodic hotplug rescan uses. Does not close existing fds;
/// a `device` / `mouse_enabled` change clears the vec first so this rebuilds the set.
fn rescan_inputs(devices: &mut Vec<(PathBuf, Device)>, cfg: &Config) {
    if let Ok(found) = input::open_input_devices(&cfg.device, cfg.mouse_enabled) {
        let open_paths: std::collections::HashSet<_> =
            devices.iter().map(|(p, _)| p.clone()).collect();
        let mut added = 0usize;
        for (p, d) in found {
            if open_paths.contains(&p) {
                continue;
            }
            if input::set_nonblocking(&d).is_ok() {
                devices.push((p, d));
                added += 1;
            }
        }
        if added > 0 || devices.is_empty() {
            eprintln!(
                "keystroke-noise: hotplug rescan → {} device(s) (+{added})",
                devices.len()
            );
        }
    }
    if devices.is_empty() {
        std::thread::sleep(Duration::from_millis(400));
    }
}

fn prepare_pollfds(pollfds: &mut Vec<libc::pollfd>, descriptors: impl IntoIterator<Item = RawFd>) {
    pollfds.clear();
    pollfds.extend(descriptors.into_iter().map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }));
}

#[derive(Default)]
struct ConfigChanges {
    config: bool,
    sound_reload: bool,
}

fn drain_config_events(
    rx: &std::sync::mpsc::Receiver<notify::Result<notify::Event>>,
    config_path: &std::path::Path,
    sound_reload_path: &std::path::Path,
) -> ConfigChanges {
    use notify::EventKind;
    let mut changes = ConfigChanges::default();
    for event in rx.try_iter().flatten() {
        if matches!(
            event.kind,
            EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
        ) {
            changes.config |= event.paths.iter().any(|path| path == config_path);
        }
        if matches!(event.kind, EventKind::Modify(_) | EventKind::Create(_)) {
            changes.sound_reload |= event.paths.iter().any(|path| path == sound_reload_path);
        }
    }
    changes
}

#[derive(Debug, PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    mode: u32,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

fn stamp(path: &std::path::Path, follow_links: bool) -> std::io::Result<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = if follow_links {
        std::fs::metadata(path)?
    } else {
        std::fs::symlink_metadata(path)?
    };
    Ok(FileStamp {
        device: meta.dev(),
        inode: meta.ino(),
        mode: meta.mode(),
        len: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        changed: (meta.ctime(), meta.ctime_nsec()),
    })
}

struct ProfileSnapshot {
    config: std::result::Result<FileStamp, std::io::ErrorKind>,
    marker: Option<FileStamp>,
}

impl ProfileSnapshot {
    fn read(config: &std::path::Path, marker: &std::path::Path) -> Self {
        Self {
            config: stamp(config, true).map_err(|error| error.kind()),
            marker: stamp(marker, false)
                .ok()
                .filter(|s| s.mode & libc::S_IFMT == libc::S_IFREG),
        }
    }

    fn changes_since(&self, previous: &Self) -> ConfigChanges {
        ConfigChanges {
            config: self.config != previous.config,
            // Deleting or unlinking a marker is not a reload request.
            sound_reload: self.marker.is_some() && self.marker != previous.marker,
        }
    }
}

fn run_daemon() -> Result<()> {
    ensure_default_sounds()?;
    let cfg_path = Config::config_path();
    let sound_reload_path = Config::sound_reload_path();
    let mut snapshot = ProfileSnapshot::read(&cfg_path, &sound_reload_path);
    let mut cfg = Config::load().unwrap_or_else(|_| {
        eprintln!("keystroke-noise: invalid config; input stays closed until repaired");
        Config::default()
    });
    let mut engine = None;
    let mut devices = Vec::new();
    let mut pollfds = Vec::new();

    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    ctrlc::set_handler(move || {
        r.store(false, Ordering::SeqCst);
    })?;

    let (tx, rx) = std::sync::mpsc::channel();
    let _watcher =
        match RecommendedWatcher::new(tx, notify::Config::default()).and_then(|mut watcher| {
            if let Some(parent) = cfg_path.parent() {
                watcher.watch(parent, RecursiveMode::NonRecursive)?;
            }
            Ok(watcher)
        }) {
            Ok(watcher) => Some(watcher),
            Err(_) => {
                eprintln!(
                    "keystroke-noise: config watch unavailable; checking profile periodically"
                );
                None
            }
        };

    eprintln!(
        "keystroke-noise: ready (enabled={}); no key/button content is logged",
        cfg.enabled
    );

    let mut last_rescan = std::time::Instant::now();
    let mut last_audio_attempt = None;
    let mut last_profile_check = std::time::Instant::now();
    const RECONCILE_PROFILE_EVERY: Duration = Duration::from_millis(250);
    const RESCAN_EVERY: Duration = Duration::from_secs(2);

    while running.load(Ordering::SeqCst) {
        // inotify stays bound to the old directory inode if a whole profile
        // is moved, replaced, or temporarily disappears. Reconcile by path
        // even without a notification; one snapshot also deduplicates bursts.
        let hint = drain_config_events(&rx, &cfg_path, &sound_reload_path);
        let changes = if hint.config
            || hint.sound_reload
            || last_profile_check.elapsed() >= RECONCILE_PROFILE_EVERY
        {
            let latest = ProfileSnapshot::read(&cfg_path, &sound_reload_path);
            let changes = latest.changes_since(&snapshot);
            snapshot = latest;
            last_profile_check = std::time::Instant::now();
            changes
        } else {
            ConfigChanges::default()
        };
        if changes.config || changes.sound_reload {
            match Config::load() {
                Err(_) => {
                    eprintln!("keystroke-noise: invalid config; input stays closed until repaired");
                    cfg.enabled = false;
                    devices.clear();
                    engine = None;
                }
                Ok(next) => {
                    let reopen = config::input_rescan_required(&cfg, &next);
                    let reload_banks =
                        changes.sound_reload || config::sound_banks_reload_required(&cfg, &next);
                    let previous = cfg;
                    cfg = next;
                    if reload_banks && cfg.enabled {
                        if let Some(active) = engine.as_mut() {
                            match AudioEngine::reload(active, &cfg) {
                                Ok(()) => eprintln!("keystroke-noise: sound banks reloaded"),
                                Err(err) => {
                                    eprintln!(
                                        "keystroke-noise: sound reload failed, keeping previous banks: {err:#}"
                                    );
                                    cfg = config::config_after_failed_bank_reload(&previous, cfg);
                                }
                            }
                        } else if changes.sound_reload {
                            eprintln!(
                                "keystroke-noise: sound reload deferred until audio is ready"
                            );
                            last_audio_attempt = None;
                        }
                    } else if changes.sound_reload {
                        eprintln!("keystroke-noise: sound reload recorded while muted; sounds will be loaded on enable");
                    }
                    if reopen {
                        // Drop the previous set so the shared rescan rebuilds it.
                        devices.clear();
                        if cfg.enabled && engine.is_some() {
                            rescan_inputs(&mut devices, &cfg);
                        }
                        last_rescan = std::time::Instant::now();
                    }
                }
            }
        }

        // Muting is a privacy control: stop holding audio and evdev descriptors.
        if !cfg.enabled {
            devices.clear();
            engine = None;
            last_audio_attempt = None;
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        if engine.is_none()
            && last_audio_attempt
                .is_none_or(|last: std::time::Instant| last.elapsed() >= RESCAN_EVERY)
        {
            last_audio_attempt = Some(std::time::Instant::now());
            match AudioEngine::new(&cfg) {
                Ok(audio) => engine = Some(audio),
                Err(err) => eprintln!("keystroke-noise: cannot start audio; will retry: {err:#}"),
            }
        }
        let Some(engine) = engine.as_mut() else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        prepare_pollfds(&mut pollfds, devices.iter().map(|(_, d)| d.as_raw_fd()));
        let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 50) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err).context("poll input devices");
        }

        let mut dropped_device = false;
        for ((path, device), pollfd) in devices.iter_mut().zip(&mut pollfds) {
            if pollfd.revents == 0 {
                continue;
            }
            // POLLERR / POLLHUP / POLLNVAL → device is gone
            if pollfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                pollfd.fd = -1;
                dropped_device = true;
                continue;
            }
            match device.fetch_events() {
                Ok(events) => {
                    for ev in events {
                        if let Some(cat) = input::event_category(&ev, cfg.mouse_enabled) {
                            let _ = engine.play(cat, &cfg);
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => {
                    // Device disappeared (unplug / node recycled) — drop immediately.
                    // Note: the FD can still pass F_GETFD after ENODEV, so do not rely on fcntl.
                    eprintln!(
                        "keystroke-noise: device read error, dropping {}: {err}",
                        path.display()
                    );
                    pollfd.fd = -1;
                    dropped_device = true;
                }
            }
        }
        if dropped_device {
            let mut polled = pollfds.iter();
            devices.retain(|_| polled.next().expect("one poll slot per device").fd >= 0);
            eprintln!(
                "keystroke-noise: now listening on {} input device(s)",
                devices.len()
            );
            // Force a rescan soon so hotplugged replacements are picked up.
            last_rescan = std::time::Instant::now()
                .checked_sub(RESCAN_EVERY)
                .unwrap_or_else(std::time::Instant::now);
        }

        // Periodic hotplug rescan: add newly appeared devices even when some FDs remain.
        // (Old bug: only rescanned when devices became empty, so a sticky dead FD blocked recovery.)
        if last_rescan.elapsed() >= RESCAN_EVERY || devices.is_empty() {
            last_rescan = std::time::Instant::now();
            rescan_inputs(&mut devices, &cfg);
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd.unwrap_or(Cmd::Daemon) {
        Cmd::Init => {
            ensure_default_sounds()?;
            let cfg = Config::load()?;
            if !Config::config_path().exists() {
                cfg.save()?;
            }
            println!("config: {}", Config::config_path().display());
            println!("enabled={}", cfg.enabled);
        }
        Cmd::Status { settings_only } => {
            let cfg = Config::load()?;
            println!("enabled={}", cfg.enabled);
            println!("volume={}", cfg.volume);
            println!("config={}", Config::config_path().display());
            if settings_only || !cfg.enabled {
                return Ok(());
            }
            match input::open_input_devices(&cfg.device, cfg.mouse_enabled) {
                Ok(devs) => {
                    println!("devices={}", devs.len());
                    for (p, d) in &devs {
                        let name = d.name().unwrap_or("unknown");
                        println!("  {} ({name})", p.display());
                    }
                }
                Err(e) => println!("devices=0 ({e})"),
            }
        }
        control @ (Cmd::Enable | Cmd::Disable) => {
            let mut cfg = Config::load()?;
            cfg.enabled = matches!(control, Cmd::Enable);
            cfg.save()?;
            println!("enabled={}", cfg.enabled);
        }
        Cmd::Toggle => {
            let mut cfg = Config::load()?;
            cfg.enabled = !cfg.enabled;
            cfg.save()?;
            notify_toggle(cfg.enabled);
        }
        Cmd::Test { category } => {
            ensure_default_sounds()?;
            let mut cfg = Config::load()?;
            cfg.enabled = true; // Explicit sample preview does not change the saved setting.
            let mut engine = AudioEngine::new(&cfg)?;
            let cat = match category.to_ascii_lowercase().as_str() {
                "normal" => Category::Normal,
                "space" => Category::Space,
                "enter" => Category::Enter,
                "modifier" | "shift" | "backspace" => Category::Modifier,
                "mouse" | "mouse-left" | "left" => Category::MouseLeft,
                "mouse-middle" | "middle" => Category::MouseMiddle,
                "mouse-right" | "right" => Category::MouseRight,
                other => anyhow::bail!("unknown category: {other}"),
            };
            for _ in 0..3 {
                engine.play(cat, &cfg)?;
                std::thread::sleep(Duration::from_millis(120));
            }
            std::thread::sleep(Duration::from_millis(350));
        }
        Cmd::Daemon => run_daemon()?,
        Cmd::CheckSounds { strict } => audio::check_sounds(&Config::load()?, strict)?,
        Cmd::SoundManifest { strict } => audio::sound_manifest(&Config::load()?, strict)?,
        Cmd::ExportPack { destination } => audio::export_pack(&Config::load()?, &destination)?,
        Cmd::CompareSounds {
            before,
            after,
            check,
        } => audio::compare_sounds(&before, &after, check)?,
        Cmd::StagePack {
            source,
            destination,
        } => audio::stage_pack(&source, &destination)?,
        Cmd::ImportPack { source } => audio::import_pack(&source)?,
        Cmd::RenderPackPreview {
            source,
            category,
            output,
            variant,
        } => audio::render_pack_preview(&source, &category, variant, &output)?,
        Cmd::InspectProfile { config, strict } => profile::inspect(config.as_deref(), strict)?,
        Cmd::ReloadSounds => {
            audio::check_sounds(&Config::load()?, false)?;
            Config::request_sound_reload()?;
            println!("Sound reload requested. A running daemon will apply it if enabled; this command does not start or unmute it.");
        }

        Cmd::Benchmark { iterations } => audio::benchmark(iterations)?,
    }
    Ok(())
}

#[cfg(test)]
mod daemon_tests {
    use super::*;
    use notify::event::{CreateKind, ModifyKind, RemoveKind, RenameMode};
    use notify::{Event, EventKind};
    use std::path::Path;

    #[test]
    fn rebuilds_poll_interest_in_place_without_reusing_readiness() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;

        let (first, mut first_peer) = UnixStream::pair().unwrap();
        let (second, _second_peer) = UnixStream::pair().unwrap();
        let a = first.as_raw_fd();
        let b = second.as_raw_fd();
        let mut pollfds = Vec::new();
        prepare_pollfds(&mut pollfds, [a, b]);
        let allocation = pollfds.as_ptr();
        let capacity = pollfds.capacity();

        first_peer.write_all(b"x").unwrap();
        for _ in 0..4096 {
            prepare_pollfds(&mut pollfds, [a, b]);
            assert_eq!(pollfds.as_ptr(), allocation);
            assert_eq!(pollfds.capacity(), capacity);
            assert!(pollfds.iter().all(|slot| slot.revents == 0));
            assert_eq!(unsafe { libc::poll(pollfds.as_mut_ptr(), 2, 0) }, 1);
            assert_eq!(pollfds[0].revents, libc::POLLIN);
            assert_eq!(pollfds[1].revents, 0);
        }

        prepare_pollfds(&mut pollfds, [b]);
        assert_eq!(pollfds.len(), 1);
        assert_eq!(pollfds[0].fd, b);
        assert_eq!(unsafe { libc::poll(pollfds.as_mut_ptr(), 1, 0) }, 0);
        prepare_pollfds(&mut pollfds, [b, a]);
        assert_eq!(pollfds.as_ptr(), allocation);
        assert_eq!(unsafe { libc::poll(pollfds.as_mut_ptr(), 2, 0) }, 1);
        assert_eq!(pollfds[1].revents, libc::POLLIN);
    }

    #[test]
    fn reconciles_replaced_profile_paths_and_ignores_removed_marker() {
        let root = std::env::temp_dir().join(format!("profile-rotation-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let active = root.join("active");
        let previous = root.join("previous");
        std::fs::create_dir(&active).unwrap();
        let config = active.join("config.toml");
        let marker = active.join("sound-reload.request");
        std::fs::write(&config, "enabled = false").unwrap();
        std::fs::write(&marker, "reload").unwrap();
        let initial = ProfileSnapshot::read(&config, &marker);

        std::fs::rename(&active, previous).unwrap();
        let missing = ProfileSnapshot::read(&config, &marker);
        let changes = missing.changes_since(&initial);
        assert!(changes.config && !changes.sound_reload);

        std::fs::create_dir(&active).unwrap();
        std::fs::write(&config, "enabled = false").unwrap();
        std::fs::write(&marker, "reload").unwrap();
        let restored = ProfileSnapshot::read(&config, &marker);
        let changes = restored.changes_since(&initial);
        assert!(changes.config && changes.sound_reload);
        let unchanged = ProfileSnapshot::read(&config, &marker).changes_since(&restored);
        assert!(!unchanged.config && !unchanged.sound_reload);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn drains_atomic_config_and_explicit_reload_events_as_one_batch() {
        let cfg = Path::new("config.toml");
        let signal = Path::new("sound-reload.request");
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(
            Event::new(EventKind::Remove(RemoveKind::File)).add_path(signal.into())
        ))
        .unwrap();
        tx.send(Ok(
            Event::new(EventKind::Create(CreateKind::File)).add_path("unrelated".into())
        ))
        .unwrap();
        let unrelated = drain_config_events(&rx, cfg, signal);
        assert!(!unrelated.config && !unrelated.sound_reload);
        for path in [cfg, signal, signal] {
            tx.send(Ok(Event::new(EventKind::Modify(ModifyKind::Name(
                RenameMode::Both,
            )))
            .add_path("pending".into())
            .add_path(path.into())))
                .unwrap();
        }
        let changes = drain_config_events(&rx, cfg, signal);
        assert!(changes.config && changes.sound_reload);
        let empty = drain_config_events(&rx, cfg, signal);
        assert!(!empty.config && !empty.sound_reload);
    }
}
