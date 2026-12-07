use crate::config::{Category, Config};
use anyhow::{Context, Result};
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use std::io::{BufReader, Cursor, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct AudioEngine {
    _stream: OutputStream,
    handle: OutputStreamHandle,
    voices: VoicePool<Sink>,
    normal: Vec<PcmSound>,
    space: Vec<PcmSound>,
    enter: Vec<PcmSound>,
    modifier: Vec<PcmSound>,
    mouse_left: Vec<PcmSound>,
    mouse_middle: Vec<PcmSound>,
    mouse_right: Vec<PcmSound>,
}

// Bound work during bursts and slow output. Keep the leading sounds rather
// than admitting arbitrarily many overlaps or queuing stale keystrokes.
const MAX_ACTIVE_VOICES: usize = 16;

struct VoicePool<T> {
    active: Vec<T>,
}

impl<T> Default for VoicePool<T> {
    fn default() -> Self {
        Self {
            active: Vec::with_capacity(MAX_ACTIVE_VOICES),
        }
    }
}

impl<T> VoicePool<T> {
    fn try_start(
        &mut self,
        finished: impl Fn(&T) -> bool,
        start: impl FnOnce() -> Result<T>,
    ) -> Result<bool> {
        self.active.retain(|voice| !finished(voice));
        if self.active.len() >= MAX_ACTIVE_VOICES {
            return Ok(false);
        }
        self.active.push(start()?);
        Ok(true)
    }
}

fn now_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
}

fn pick<T>(bank: &[T], seed: u64) -> Option<&T> {
    if bank.is_empty() {
        return None;
    }
    let i = (seed.wrapping_mul(0x9E3779B97F4A7C15) >> 32) as usize % bank.len();
    Some(&bank[i])
}

fn jitter_speed(seed: u64) -> f32 {
    let x = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let r = ((x >> 33) as f32) / (u32::MAX as f32);
    0.98 + r * 0.04
}

#[derive(Clone)]
struct PcmSound {
    samples: Arc<[f32]>,
    channels: u16,
    sample_rate: u32,
}

impl PcmSound {
    fn decode<R: std::io::Read + std::io::Seek + Send + Sync + 'static>(reader: R) -> Result<Self> {
        let decoder = Decoder::new(BufReader::new(reader)).context("decode audio sample")?;
        let channels = decoder.channels();
        let sample_rate = decoder.sample_rate();
        anyhow::ensure!(channels > 0 && sample_rate > 0, "invalid audio format");
        let samples: Vec<f32> = decoder
            .convert_samples()
            .take(MAX_DECODED_SAMPLES + 1)
            .collect();
        anyhow::ensure!(
            samples.len() <= MAX_DECODED_SAMPLES,
            "sound exceeds the decoded sample limit"
        );
        anyhow::ensure!(
            !samples.is_empty() && samples.len().is_multiple_of(usize::from(channels)),
            "empty audio sample or incomplete channel frame"
        );
        Ok(Self {
            samples: samples.into(),
            channels,
            sample_rate,
        })
    }

    fn source(&self) -> PcmSource {
        PcmSource {
            sound: self.clone(),
            cursor: 0,
        }
    }
}

struct PcmSource {
    sound: PcmSound,
    cursor: usize,
}

impl Iterator for PcmSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sample = *self.sound.samples.get(self.cursor)?;
        self.cursor += 1;
        Some(sample)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.sound.samples.len() - self.cursor;
        (remaining, Some(remaining))
    }
}

impl Source for PcmSource {
    fn current_frame_len(&self) -> Option<usize> {
        None // The channels and sample rate remain constant throughout this clip.
    }

    fn channels(&self) -> u16 {
        self.sound.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sound.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        let frames = self.sound.samples.len() / usize::from(self.channels());
        Some(Duration::from_secs_f64(
            frames as f64 / f64::from(self.sample_rate()),
        ))
    }
}

const MAX_ENCODED_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DECODED_SAMPLES: usize = 1_000_000;
const MAX_MANIFEST_BYTES: u64 = 128 * 1024;
const MANIFEST_FINGERPRINT: &str = "fnv1a64-channels-rate-length-pcm-f32le-v1";
const MAX_BANK_VARIANTS: usize = 32;
const MAX_BANK_SAMPLES: usize = 4_000_000;

fn read_regular(path: &Path, limit: u64, kind: &str, limit_label: &str) -> Result<Vec<u8>> {
    read_regular_with_flags(path, limit, kind, limit_label, 0)
}

fn read_regular_with_flags(
    path: &Path,
    limit: u64,
    kind: &str,
    limit_label: &str,
    flags: libc::c_int,
) -> Result<Vec<u8>> {
    // O_PATH pins an inode without opening it for data I/O. Check that exact inode
    // before reopening it for reading: never treat an evdev/TTY/FIFO as a sound.
    let inode = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | flags)
        .open(path)
        .with_context(|| format!("find {kind} {path:?}"))?;
    let metadata = inode.metadata().context("inspect file")?;
    anyhow::ensure!(metadata.is_file(), "{kind} is not a regular file: {path:?}");
    anyhow::ensure!(
        metadata.len() <= limit,
        "{kind} exceeds the {limit_label} file limit: {path:?}"
    );
    let file = std::fs::File::open(format!("/proc/self/fd/{}", inode.as_raw_fd()))
        .with_context(|| format!("open {kind} {path:?}"))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {kind} {path:?}"))?;
    anyhow::ensure!(
        bytes.len() as u64 <= limit,
        "{kind} exceeds the {limit_label} file limit: {path:?}"
    );
    Ok(bytes)
}

fn load_file(path: &Path) -> Result<PcmSound> {
    let bytes = read_regular(path, MAX_ENCODED_BYTES, "sound", "16 MiB")?;
    PcmSound::decode(Cursor::new(bytes)).with_context(|| format!("load sound {path:?}"))
}

struct LoadedBanks {
    normal: Vec<PcmSound>,
    space: Vec<PcmSound>,
    enter: Vec<PcmSound>,
    modifier: Vec<PcmSound>,
    mouse_left: Vec<PcmSound>,
    mouse_middle: Vec<PcmSound>,
    mouse_right: Vec<PcmSound>,
}

struct BankSpec<'a> {
    name: &'static str,
    primary: &'a str,
    group: &'static str,
    prefix: &'static str,
    fallback_prefix: Option<&'static str>,
}

fn bank_specs(cfg: &Config) -> [BankSpec<'_>; 7] {
    [
        BankSpec {
            name: "normal",
            primary: &cfg.normal_sound,
            group: "buckle",
            prefix: "normal-",
            fallback_prefix: None,
        },
        BankSpec {
            name: "space",
            primary: &cfg.space_sound,
            group: "buckle",
            prefix: "space",
            fallback_prefix: None,
        },
        BankSpec {
            name: "enter",
            primary: &cfg.enter_sound,
            group: "buckle",
            prefix: "enter",
            fallback_prefix: None,
        },
        BankSpec {
            name: "modifier",
            primary: &cfg.modifier_sound,
            group: "buckle",
            prefix: "modifier",
            fallback_prefix: None,
        },
        BankSpec {
            name: "mouse-left",
            primary: &cfg.mouse_left_sound,
            group: "mouse",
            prefix: "mouse-left",
            fallback_prefix: None,
        },
        BankSpec {
            name: "mouse-middle",
            primary: &cfg.mouse_middle_sound,
            group: "mouse",
            prefix: "mouse-middle",
            fallback_prefix: Some("mouse-left"),
        },
        BankSpec {
            name: "mouse-right",
            primary: &cfg.mouse_right_sound,
            group: "mouse",
            prefix: "mouse-right",
            fallback_prefix: Some("mouse-left"),
        },
    ]
}

fn load_banks(cfg: &Config) -> Result<LoadedBanks> {
    let root = Config::assets_dir();
    let [normal, space, enter, modifier, mouse_left, mouse_middle, mouse_right] = bank_specs(cfg);
    let load = |spec| resolved_bank(cfg, &root, &spec, &mut Vec::new());
    Ok(LoadedBanks {
        normal: load(normal)?,
        space: load(space)?,
        enter: load(enter)?,
        modifier: load(modifier)?,
        mouse_left: load(mouse_left)?,
        mouse_middle: load(mouse_middle)?,
        mouse_right: load(mouse_right)?,
    })
}

fn resolved_bank(
    cfg: &Config,
    root: &Path,
    spec: &BankSpec<'_>,
    notes: &mut Vec<String>,
) -> Result<Vec<PcmSound>> {
    let primary = cfg.sound_path(spec.primary);
    let variants = root.join(spec.group);
    let mut sounds = Vec::new();
    match primary.metadata() {
        Ok(_) => sounds.push(load_file(&primary)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            notes.push(format!("missing primary {primary:?}"));
        }
        Err(err) => return Err(err).with_context(|| format!("inspect primary {primary:?}")),
    }
    let mut variants_for = |prefix: &str, sounds: &mut Vec<PcmSound>| {
        let entries = match std::fs::read_dir(&variants) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                notes.push(format!("cannot list {variants:?}: {e}"));
                return;
            }
        };
        let mut paths = std::collections::BTreeSet::<PathBuf>::new();
        let mut capped = false;
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    notes.push(format!("cannot read variant entry: {e}"));
                    continue;
                }
            };
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) == Some("wav")
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(prefix))
            {
                paths.insert(path);
                if paths.len() > MAX_BANK_VARIANTS {
                    paths.pop_last();
                    capped = true;
                }
            }
        }
        if capped {
            notes.push(format!(
                "only first {MAX_BANK_VARIANTS} sorted variants considered for {prefix}"
            ));
        }
        let mut samples: usize = sounds.iter().map(|sound| sound.samples.len()).sum();
        for path in paths {
            match load_file(&path) {
                Ok(sound) if samples + sound.samples.len() <= MAX_BANK_SAMPLES => {
                    samples += sound.samples.len();
                    sounds.push(sound);
                }
                Ok(_) => {
                    notes.push(format!(
                        "skipped {}: bank sample limit reached",
                        path.display()
                    ));
                }
                Err(e) => notes.push(format!("skipped {path:?}: {e:#}")),
            }
        }
    };
    variants_for(spec.prefix, &mut sounds);
    if sounds.is_empty() {
        if let Some(prefix) = spec.fallback_prefix {
            variants_for(prefix, &mut sounds);
            if !sounds.is_empty() {
                notes.push(format!("using {prefix} fallback variants"));
            }
        }
    }
    anyhow::ensure!(
        !sounds.is_empty(),
        "no decodable clips for {primary:?} / {}/{}*",
        spec.group,
        spec.prefix
    );
    Ok(sounds)
}

/// Validate the same local banks the daemon would load, without opening audio
/// or input devices, installing defaults or changing configuration.
pub fn check_sounds(cfg: &Config, strict: bool) -> Result<()> {
    let root = Config::assets_dir();
    let mut errors = 0;
    let mut warnings = 0;
    for spec in bank_specs(cfg) {
        let mut notes = Vec::new();
        match resolved_bank(cfg, &root, &spec, &mut notes) {
            Ok(clips) => println!(
                "{}: OK ({} clip{})",
                spec.name,
                clips.len(),
                if clips.len() == 1 { "" } else { "s" }
            ),
            Err(error) => {
                errors += 1;
                println!("{}: ERROR: {error:#}", spec.name);
            }
        }
        for note in notes {
            warnings += 1;
            println!("{}: WARNING: {note}", spec.name);
        }
    }
    println!(
        "sound banks: {} ready, {errors} failed, {warnings} warning(s)",
        7 - errors
    );
    anyhow::ensure!(
        errors == 0 && (!strict || warnings == 0),
        "sound bank validation failed"
    );
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ManifestClip {
    channels: u16,
    sample_rate_hz: u32,
    frames: usize,
    fingerprint: String,
}

impl ManifestClip {
    fn of(sound: &PcmSound) -> Self {
        // Non-cryptographic FNV-1a, over explicitly little-endian decoded
        // samples plus channels/rate/length. This only runs in the manifest
        // CLI, not when the daemon loads or plays a sound.
        let mut hash = 14_695_981_039_346_656_037_u64;
        let header = sound
            .channels
            .to_le_bytes()
            .into_iter()
            .chain(sound.sample_rate.to_le_bytes())
            .chain((sound.samples.len() as u64).to_le_bytes());
        for b in header.chain(sound.samples.iter().flat_map(|s| s.to_bits().to_le_bytes())) {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(1_099_511_628_211);
        }
        Self {
            channels: sound.channels,
            sample_rate_hz: sound.sample_rate,
            frames: sound.samples.len() / usize::from(sound.channels),
            fingerprint: format!("{hash:016x}"),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestBank {
    category: String,
    ready: bool,
    warnings: usize,
    clips: Vec<ManifestClip>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SoundManifest {
    schema_version: u8,
    fingerprint_algorithm: String,
    ready_banks: usize,
    failed_banks: usize,
    warnings: usize,
    banks: Vec<ManifestBank>,
}

/// Stable path-free stdout TOML. A failed bank still appears as such so that
/// comparison tools receive a valid partial report and a nonzero exit code.
pub fn sound_manifest(cfg: &Config, strict: bool) -> Result<()> {
    let root = Config::assets_dir();
    let banks: Vec<_> = bank_specs(cfg)
        .iter()
        .map(|spec| {
            let mut notes = Vec::new();
            let result = resolved_bank(cfg, &root, spec, &mut notes);
            let ready = result.is_ok();
            let clips = result
                .unwrap_or_default()
                .iter()
                .map(ManifestClip::of)
                .collect();
            ManifestBank {
                category: spec.name.into(),
                ready,
                warnings: notes.len(),
                clips,
            }
        })
        .collect();
    let ready_banks = banks.iter().filter(|bank| bank.ready).count();
    let report = SoundManifest {
        schema_version: 1,
        fingerprint_algorithm: MANIFEST_FINGERPRINT.into(),
        ready_banks,
        failed_banks: banks.len() - ready_banks,
        warnings: banks.iter().map(|bank| bank.warnings).sum(),
        banks,
    };
    print!(
        "{}",
        toml::to_string_pretty(&report).context("encode sound manifest")?
    );
    anyhow::ensure!(
        report.failed_banks == 0 && (!strict || report.warnings == 0),
        "sound bank validation failed; use check-sounds for diagnostic details"
    );
    Ok(())
}

fn read_manifest(path: &Path, which: &str) -> Result<SoundManifest> {
    // Comparison messages deliberately identify only the argument role.
    // Neither untrusted TOML diagnostics nor argument paths are printed.
    let bytes = read_regular(path, MAX_MANIFEST_BYTES, "manifest", "128 KiB").map_err(|_| {
        anyhow::anyhow!("{which} manifest must be a readable regular file up to 128 KiB")
    })?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| anyhow::anyhow!("{which} manifest is not UTF-8 text"))?;
    let manifest: SoundManifest = toml::from_str(text)
        .map_err(|_| anyhow::anyhow!("{which} manifest is not a valid sound-manifest document"))?;
    validate_manifest(&manifest).with_context(|| format!("invalid {which} manifest"))?;
    Ok(manifest)
}

fn validate_manifest(manifest: &SoundManifest) -> Result<()> {
    anyhow::ensure!(
        manifest.schema_version == 1 && manifest.fingerprint_algorithm == MANIFEST_FINGERPRINT,
        "unsupported schema or fingerprint algorithm"
    );
    let default = Config::default();
    let specs = bank_specs(&default);
    anyhow::ensure!(manifest.banks.len() == specs.len(), "wrong bank count");
    let mut ready = 0;
    let mut warnings = 0usize;
    for (expected, bank) in specs.iter().zip(&manifest.banks) {
        anyhow::ensure!(
            bank.category == expected.name,
            "unexpected category or order"
        );
        anyhow::ensure!(
            bank.ready != bank.clips.is_empty() && bank.clips.len() <= MAX_BANK_VARIANTS + 1,
            "inconsistent bank status or clip count"
        );
        ready += usize::from(bank.ready);
        warnings = warnings
            .checked_add(bank.warnings)
            .context("warning count overflow")?;
        let mut bank_samples = 0;
        for clip in &bank.clips {
            anyhow::ensure!(
                clip.channels > 0 && clip.sample_rate_hz > 0 && clip.frames > 0,
                "invalid clip dimensions"
            );
            let count = clip
                .frames
                .checked_mul(usize::from(clip.channels))
                .filter(|n| *n <= MAX_DECODED_SAMPLES)
                .context("clip exceeds sample limit")?;
            bank_samples += count;
            anyhow::ensure!(
                bank_samples <= MAX_BANK_SAMPLES,
                "bank exceeds sample limit"
            );
            anyhow::ensure!(
                clip.fingerprint.len() == 16
                    && clip
                        .fingerprint
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid clip fingerprint"
            );
        }
    }
    anyhow::ensure!(
        manifest.ready_banks == ready
            && manifest.failed_banks == specs.len() - ready
            && manifest.warnings == warnings,
        "inconsistent manifest totals"
    );
    Ok(())
}

/// Compare two exported manifests, without reading sound files or the profile.
pub fn compare_sounds(before: &Path, after: &Path, check: bool) -> Result<()> {
    let before = read_manifest(before, "before")?;
    let after = read_manifest(after, "after")?;
    let (mut changed, mut unchanged, mut unavailable) = (0, 0, 0);
    for (a, b) in before.banks.iter().zip(&after.banks) {
        if !a.ready || !b.ready {
            unavailable += 1;
            let state = match (a.ready, b.ready) {
                (false, false) => "both",
                (false, true) => "before only",
                (true, false) => "after only",
                (true, true) => unreachable!(),
            };
            println!("{}: unavailable ({state})", a.category);
        } else if a.clips != b.clips || a.warnings != b.warnings {
            changed += 1;
            println!(
                "{}: changed (clips {} -> {}; warnings {} -> {})",
                a.category,
                a.clips.len(),
                b.clips.len(),
                a.warnings,
                b.warnings
            );
        } else {
            unchanged += 1;
            println!(
                "{}: unchanged (clips {}; warnings {})",
                a.category,
                a.clips.len(),
                a.warnings
            );
        }
    }
    println!(
        "sound comparison: {changed} changed, {unchanged} unchanged, {unavailable} unavailable"
    );
    anyhow::ensure!(
        unavailable == 0,
        "comparison incomplete: at least one bank was unavailable"
    );
    anyhow::ensure!(!check || changed == 0, "sound manifests differ");
    Ok(())
}

// Export the effective decoded banks, never source file names or WAV chunks.
// Rodio decodes to PCM16 before our f32 cache. Reverse that exact mapping.
fn write_pack_clip(path: &Path, sound: &PcmSound) -> Result<()> {
    use std::io::{BufWriter, Write};
    let block = sound
        .channels
        .checked_mul(2)
        .context("invalid channel count for WAV export")?;
    let rate = sound
        .sample_rate
        .checked_mul(u32::from(block))
        .context("invalid byte rate for WAV export")?;
    let data_bytes = u32::try_from(sound.samples.len())?
        .checked_mul(2)
        .context("oversized WAV clip")?;
    let mut output = BufWriter::new(
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?,
    );
    output.write_all(b"RIFF")?;
    output.write_all(&(36 + data_bytes).to_le_bytes())?;
    output.write_all(b"WAVEfmt ")?;
    output.write_all(&16_u32.to_le_bytes())?;
    output.write_all(&1_u16.to_le_bytes())?; // WAVE_FORMAT_PCM
    output.write_all(&sound.channels.to_le_bytes())?;
    output.write_all(&sound.sample_rate.to_le_bytes())?;
    output.write_all(&rate.to_le_bytes())?;
    output.write_all(&block.to_le_bytes())?;
    output.write_all(&16_u16.to_le_bytes())?;
    output.write_all(b"data")?;
    output.write_all(&data_bytes.to_le_bytes())?;
    for sample in sound.samples.iter() {
        let pcm = sample * 32768.0;
        anyhow::ensure!(
            pcm.fract() == 0.0 && (-32768.0..=32767.0).contains(&pcm),
            "sample cannot be represented as PCM16"
        );
        output.write_all(&(pcm as i16).to_le_bytes())?;
    }
    output.flush()?;
    Ok(())
}

fn pinned_dir(path: &Path, nofollow: bool) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(
            libc::O_PATH | libc::O_DIRECTORY | if nofollow { libc::O_NOFOLLOW } else { 0 },
        )
        .open(path)
}

fn fd_path(file: &std::fs::File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn is_active_profile_path(path: &Path) -> bool {
    let active = Config::config_dir();
    let active_under = active
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .map(|p| {
            p.join(
                active
                    .file_name()
                    .expect("config directory always has a name"),
            )
        });
    active_under.is_some_and(|p| path.starts_with(p))
        || active.canonicalize().is_ok_and(|p| path.starts_with(p))
}

// Publish only into an existing, trusted destination parent. Keep a handle to
// that parent across validation, publication and cleanup.
fn write_new_pack(
    dest: &Path,
    source: Option<&Path>,
    importing: bool,
    write: impl FnOnce(&Path) -> Result<usize>,
) -> Result<usize> {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    let name = dest
        .file_name()
        .context("choose a new directory for the pack")?;
    let parent = dest
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent_path = parent;
    let parent = pinned_dir(parent_path, importing).context("open pack destination parent")?;
    let pinned = fd_path(&parent);
    let actual_parent = pinned
        .canonicalize()
        .context("resolve pack destination parent")?;
    let dest = pinned.join(name);
    let target = actual_parent.join(name);
    anyhow::ensure!(
        importing || !is_active_profile_path(&target),
        "pack destination must be outside the active profile"
    );
    if let Some(source) = source {
        anyhow::ensure!(
            !target.starts_with(source),
            "pack destination must be outside the source pack"
        );
    }
    match dest.symlink_metadata() {
        Ok(_) => anyhow::bail!("pack destination already exists"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
        Err(err) => return Err(err).context("inspect pack destination"),
    }
    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
    let staging = loop {
        let suffix = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = pinned.join(format!(
            ".keystroke-noise-pack.{}.{suffix}.tmp",
            std::process::id()
        ));
        match std::fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => break path,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err).context("create private staging directory"),
        }
    };
    let result = (|| -> Result<usize> {
        let total = write(&staging)?;
        let mut profile = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(staging.join("config.toml"))?;
        profile.write_all(toml::to_string_pretty(&Config::default())?.as_bytes())?;
        if importing {
            use std::os::unix::fs::MetadataExt;
            let opened = parent.metadata()?;
            let now = pinned_dir(parent_path, true)
                .and_then(|dir| dir.metadata())
                .context("recheck profile parent before publication")?;
            anyhow::ensure!(
                (opened.dev(), opened.ino()) == (now.dev(), now.ino()),
                "profile parent changed during import; retry with a stable parent"
            );
        }
        let source_name = std::ffi::CString::new(staging.file_name().unwrap().as_bytes())?;
        let dest_name = std::ffi::CString::new(name.as_bytes())?;
        let rc = unsafe {
            libc::renameat2(
                parent.as_raw_fd(),
                source_name.as_ptr(),
                parent.as_raw_fd(),
                dest_name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error())
                .context("publish pack without replacing the destination");
        }
        Ok(total)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

fn pack_clip_path(spec: &BankSpec<'_>, index: usize) -> PathBuf {
    if index == 0 {
        PathBuf::from(format!("{}.wav", spec.name))
    } else {
        Path::new(spec.group).join(format!("{}-{index:02}.wav", spec.name))
    }
}

/// Create a self-contained muted profile directory for explicit reuse.
pub fn export_pack(cfg: &Config, dest: &Path) -> Result<()> {
    let total = write_new_pack(dest, None, false, |staging| {
        let root = Config::assets_dir();
        let sounds = staging.join("sounds");
        std::fs::create_dir(&sounds)?;
        let mut total = 0;
        for spec in bank_specs(cfg) {
            let mut notes = Vec::new();
            let bank = resolved_bank(cfg, &root, &spec, &mut notes)
                .with_context(|| format!("export {} bank", spec.name))?;
            if !notes.is_empty() {
                eprintln!(
                    "{}: exporting effective clips ({} warning(s)); see check-sounds for details",
                    spec.name,
                    notes.len()
                );
            }
            for (index, sound) in bank.iter().enumerate() {
                let output = sounds.join(pack_clip_path(&spec, index));
                if index != 0 {
                    std::fs::create_dir_all(output.parent().unwrap())?;
                }
                write_pack_clip(&output, sound)
                    .with_context(|| format!("write {} clip {index}", spec.name))?;
                total += 1;
            }
        }
        Ok(total)
    })?;
    println!("Exported {total} clips and a muted template; no profile was activated.");
    Ok(())
}

const PORTABLE_WAV_LIMIT: u64 = 44 + 2 * MAX_DECODED_SAMPLES as u64;

// The export format is canonical PCM16. Check its exact layout so staging
// neither interprets arbitrary codecs nor copies trailing metadata.
fn portable_pcm_samples(bytes: &[u8]) -> Result<usize> {
    anyhow::ensure!(bytes.len() >= 44, "truncated PCM16 WAV header");
    let u16_at = |i| u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap());
    let u32_at = |i| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let data = bytes.len() - 44;
    let block = u16_at(32);
    anyhow::ensure!(
        &bytes[..4] == b"RIFF"
            && &bytes[8..16] == b"WAVEfmt "
            && &bytes[36..40] == b"data"
            && u32_at(4) as usize == bytes.len() - 8
            && u32_at(16) == 16
            && u16_at(20) == 1
            && u16_at(34) == 16
            && u32_at(40) as usize == data
            && data > 0
            && data.is_multiple_of(2)
            && block != 0
            && u16_at(22).checked_mul(2) == Some(block)
            && data.is_multiple_of(usize::from(block))
            && u32_at(24) > 0
            && u32_at(24).checked_mul(u32::from(block)) == Some(u32_at(28)),
        "clip is not canonical PCM16 WAV from export-pack"
    );
    Ok(data / 2)
}

/// Render a deterministic three-click audition; never open an audio stream.
pub fn render_pack_preview(
    source: &Path,
    category: &str,
    variant: usize,
    dest: &Path,
) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    let config = Config::default();
    let bank = bank_specs(&config).into_iter().find(|spec| spec.name == category)
        .context("unknown category; choose normal, space, enter, modifier, mouse-left, mouse-middle or mouse-right")?;
    anyhow::ensure!(
        variant <= MAX_BANK_VARIANTS,
        "variant must be between 0 and {MAX_BANK_VARIANTS}"
    );
    let source: PathBuf = source.components().collect();
    let source = pinned_dir(&source, true).context("open source pack (no symlinks)")?;
    let source_path = fd_path(&source);
    let resolved = source_path.canonicalize().context("resolve pack path")?;
    anyhow::ensure!(
        !is_active_profile_path(&resolved),
        "pack source must be outside the active profile"
    );
    let sounds =
        pinned_dir(&source_path.join("sounds"), true).context("open pack sounds (no symlinks)")?;
    let clip = pack_clip_path(&bank, variant);
    let group = if variant > 0 {
        Some(
            pinned_dir(&fd_path(&sounds).join(bank.group), true)
                .context("open variants (no symlinks)")?,
        )
    } else {
        None
    };
    let input = fd_path(group.as_ref().unwrap_or(&sounds)).join(clip.file_name().unwrap());
    let bytes = read_regular_with_flags(
        &input,
        PORTABLE_WAV_LIMIT,
        "pack clip",
        "2,000,044-byte",
        libc::O_NOFOLLOW,
    )?;
    portable_pcm_samples(&bytes)?;

    let channels = u16::from_le_bytes([bytes[22], bytes[23]]);
    let rate = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
    anyhow::ensure!(
        (1..=2).contains(&channels) && (8000..=192000).contains(&rate),
        "preview requires mono or stereo at 8–192 kHz"
    );
    let block = usize::from(channels) * 2;
    let samples = &bytes[44..];
    anyhow::ensure!(
        samples.len() / block <= rate as usize * 3,
        "preview clip must be at most three seconds"
    );
    let silence = vec![0_u8; (rate as usize * 15 / 100) * block];
    let data_bytes = u32::try_from(samples.len() * 3 + silence.len() * 2)?;
    let mut header = bytes[..44].to_vec();
    header[4..8].copy_from_slice(&(data_bytes + 36).to_le_bytes());
    header[40..44].copy_from_slice(&data_bytes.to_le_bytes());

    let output_name = dest.file_name().context("choose a new .wav output")?;
    anyhow::ensure!(
        dest.extension().is_some_and(|ext| ext == "wav"),
        "choose a new .wav output"
    );
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = pinned_dir(parent, false).context("open output parent")?;
    let directory = fd_path(&parent);
    let canonical = directory.canonicalize()?.join(output_name);
    anyhow::ensure!(
        !is_active_profile_path(&canonical) && !canonical.starts_with(&resolved),
        "output must be outside the source pack and active profile"
    );
    let dest = directory.join(output_name);
    static NEXT_OUTPUT: AtomicU64 = AtomicU64::new(0);
    let (pending, mut file) = loop {
        let seq = NEXT_OUTPUT.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            ".keystroke-preview.{}.{seq}.tmp",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => break (path, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("create private preview"),
        }
    };
    let result = (|| -> Result<()> {
        file.write_all(&header)?;
        for repetition in 0..3 {
            if repetition != 0 {
                file.write_all(&silence)?;
            }
            file.write_all(samples)?;
        }
        file.flush()?;
        std::fs::hard_link(&pending, &dest)
            .context("publish preview without replacing an existing file")?;
        Ok(())
    })();
    let _ = std::fs::remove_file(pending);
    result?;
    println!("Wrote three {category} samples (variant {variant}) with 150 ms gaps; no audio was played or profile activated.");
    Ok(())
}

pub fn stage_pack(source: &Path, dest: &Path) -> Result<()> {
    let total = copy_portable_pack(source, dest, false)?;
    println!("Staged {total} clips and a fresh muted template; no profile was activated.");
    Ok(())
}

pub fn import_pack(source: &Path) -> Result<()> {
    let total = copy_portable_pack(source, &Config::config_dir(), true)?;
    println!("Imported {total} clips into a new muted profile. No service was started and no audio was played.");
    Ok(())
}

fn copy_portable_pack(source: &Path, dest: &Path, importing: bool) -> Result<usize> {
    use std::io::Write;
    // Components remove trailing slash and "." so O_NOFOLLOW applies to
    // the actual final directory component, even when supplied with a slash.
    let source: PathBuf = source.components().collect();
    let source = pinned_dir(&source, true).context("open source pack directory (no symlinks)")?;
    let source_path = fd_path(&source);
    let resolved = source_path
        .canonicalize()
        .context("resolve source pack path")?;
    anyhow::ensure!(
        !is_active_profile_path(&resolved),
        "pack source must be outside the active profile"
    );
    let sounds_dir = pinned_dir(&source_path.join("sounds"), true)
        .context("open pack sounds directory (no symlinks)")?;
    let sounds = fd_path(&sounds_dir);
    let optional_dir = |group: &str| match pinned_dir(&sounds.join(group), true) {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("open {group} variants directory (no symlinks)")),
    };
    let buckle = optional_dir("buckle")?;
    let mouse = optional_dir("mouse")?;
    write_new_pack(dest, Some(&resolved), importing, |staging| {
        let output = staging.join("sounds");
        std::fs::create_dir(&output)?;
        let mut total = 0;
        for spec in bank_specs(&Config::default()) {
            let group = if spec.group == "buckle" {
                &buckle
            } else {
                &mouse
            };
            let mut samples = 0;
            let mut missing_variant = false;
            for index in 0..=MAX_BANK_VARIANTS {
                let name = pack_clip_path(&spec, index);
                let input = if index == 0 {
                    sounds.join(&name)
                } else if let Some(group) = group {
                    fd_path(group).join(name.file_name().unwrap())
                } else {
                    break;
                };
                let bytes = match read_regular_with_flags(
                    &input,
                    PORTABLE_WAV_LIMIT,
                    "pack clip",
                    "2,000,044-byte",
                    libc::O_NOFOLLOW,
                ) {
                    Ok(bytes) => bytes,
                    Err(e)
                        if index > 0
                            && e.downcast_ref::<std::io::Error>()
                                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                    {
                        missing_variant = true;
                        continue;
                    }
                    Err(e) => return Err(e).with_context(|| format!("read staged clip {name:?}")),
                };
                anyhow::ensure!(
                    !missing_variant,
                    "non-contiguous variants in {} bank",
                    spec.name
                );
                let pcm_samples =
                    portable_pcm_samples(&bytes).with_context(|| format!("validate {name:?}"))?;
                if importing {
                    let decoded = PcmSound::decode(std::io::Cursor::new(bytes.clone()))
                        .with_context(|| format!("decode imported clip {name:?}"))?;
                    anyhow::ensure!(
                        decoded.samples.len() == pcm_samples
                            && decoded.channels == u16::from_le_bytes([bytes[22], bytes[23]])
                            && decoded.sample_rate
                                == u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
                        "decoder format differs from the header for {name:?}"
                    );
                }
                samples += pcm_samples;
                anyhow::ensure!(
                    samples <= MAX_BANK_SAMPLES,
                    "{} bank sample limit exceeded",
                    spec.name
                );
                let file = output.join(name);
                if index > 0 {
                    std::fs::create_dir_all(file.parent().unwrap())?;
                }
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(file)?
                    .write_all(&bytes)?;
                total += 1;
            }
        }
        Ok(total)
    })
}

impl AudioEngine {
    pub fn new(cfg: &Config) -> Result<Self> {
        // A bad bank must neither open the backend on every retry nor have
        // its useful diagnostic masked by a missing audio session.
        let banks = load_banks(cfg).context("prepare sound banks")?;
        let (stream, handle) = OutputStream::try_default().context("open audio output")?;
        Ok(Self {
            _stream: stream,
            handle,
            voices: VoicePool::default(),
            normal: banks.normal,
            space: banks.space,
            enter: banks.enter,
            modifier: banks.modifier,
            mouse_left: banks.mouse_left,
            mouse_middle: banks.mouse_middle,
            mouse_right: banks.mouse_right,
        })
    }

    /// Swap decoded audio clips. Does not drop or reopen the existing `OutputStream`.
    ///
    /// Volume and `enabled` are read from `Config` in `play` and must not come
    /// through here. Call only when `sound_banks_reload_required` is true; a
    /// failed load leaves the previous banks and the open stream in place.
    pub fn reload(&mut self, cfg: &Config) -> Result<()> {
        let banks = load_banks(cfg)?;
        self.normal = banks.normal;
        self.space = banks.space;
        self.enter = banks.enter;
        self.modifier = banks.modifier;
        self.mouse_left = banks.mouse_left;
        self.mouse_middle = banks.mouse_middle;
        self.mouse_right = banks.mouse_right;
        Ok(())
    }

    /// False means muted, silent or saturated; excess sounds are not queued.
    pub fn play(&mut self, cat: Category, cfg: &Config) -> Result<bool> {
        let vol = cfg.playback_gain(cat);
        if !cfg.enabled || vol == 0.0 {
            return Ok(false);
        }
        let bank = match cat {
            Category::Normal => &self.normal,
            Category::Space => &self.space,
            Category::Enter => &self.enter,
            Category::Modifier => &self.modifier,
            Category::MouseLeft => &self.mouse_left,
            Category::MouseMiddle => &self.mouse_middle,
            Category::MouseRight => &self.mouse_right,
        };
        let seed = now_seed() ^ ((cat as u64) << 17);
        let Some(sound) = pick(bank, seed) else {
            return Ok(false);
        };
        let is_mouse = matches!(
            cat,
            Category::MouseLeft | Category::MouseMiddle | Category::MouseRight
        );
        self.voices.try_start(Sink::empty, || {
            let sink = Sink::try_new(&self.handle).context("start a sound voice")?;
            sink.set_volume(vol);
            // Each playback has its own cursor over shared PCM. Mouse sounds
            // avoid startup jitter. Retain ownership so mute drops voices.
            if is_mouse {
                sink.append(sound.source());
            } else {
                sink.append(sound.source().speed(jitter_speed(seed)));
            }
            Ok(sink)
        })
    }
}

/// Compare matched synthetic event-to-first-sample preparation paths; no OS I/O.
pub fn benchmark(iterations: usize) -> Result<()> {
    use std::{hint::black_box, io::Cursor, time::Instant};
    anyhow::ensure!(
        (1..=100_000).contains(&iterations),
        "iterations must be between 1 and 100000"
    );
    let wav = include_bytes!("../assets/mouse-left.wav").to_vec();
    let cached = PcmSound::decode(Cursor::new(wav.clone()))?;
    let event = evdev::InputEvent::new(evdev::EventType::KEY, evdev::Key::BTN_LEFT.code(), 1);
    let prepare_old = || -> Result<()> {
        anyhow::ensure!(
            crate::input::event_category(black_box(&event), true) == Some(Category::MouseLeft)
        );
        let mut decoder =
            Decoder::new(BufReader::new(Cursor::new(wav.clone())))?.convert_samples::<f32>();
        black_box(decoder.next());
        Ok(())
    };
    let prepare_new = || -> Result<()> {
        anyhow::ensure!(
            crate::input::event_category(black_box(&event), true) == Some(Category::MouseLeft)
        );
        black_box(cached.source().next());
        Ok(())
    };
    for _ in 0..100 {
        prepare_old()?;
        prepare_new()?;
    }
    let mut old = Vec::with_capacity(iterations);
    let mut new = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        prepare_old()?;
        old.push(start.elapsed().as_nanos());
        let start = Instant::now();
        prepare_new()?;
        new.push(start.elapsed().as_nanos());
    }
    old.sort_unstable();
    new.sort_unstable();
    let index = (iterations * 95).div_ceil(100) - 1;
    println!("synthetic preparation only; excludes evdev polling, audio mixer and output");
    println!(
        "iterations={iterations} previous_p95_ns={} cached_p95_ns={}",
        old[index], new[index]
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_is_bounded_and_real_rodio_queues_reclaim_a_finished_voice() {
        let mut voices = VoicePool::default();
        let mut queues = Vec::new();
        for index in 0..512 {
            let started = voices
                .try_start(Sink::empty, || {
                    let (sink, queue) = Sink::new_idle();
                    sink.append(rodio::buffer::SamplesBuffer::new(
                        1,
                        48000,
                        vec![0.25_f32; 32],
                    ));
                    queues.push(queue);
                    Ok(sink)
                })
                .unwrap();
            assert_eq!(started, index < MAX_ACTIVE_VOICES);
        }
        assert_eq!(queues.len(), MAX_ACTIVE_VOICES);
        assert_eq!(
            queues[0].by_ref().take(40).filter(|v| *v == 0.25).count(),
            32
        );
        assert!(voices.active[0].empty());
        let rejected = voices.try_start(Sink::empty, || anyhow::bail!("synthetic backend failure"));
        assert!(rejected.is_err());
        assert_eq!(voices.active.len(), MAX_ACTIVE_VOICES - 1);
        assert!(voices
            .try_start(Sink::empty, || {
                let (sink, _queue) = Sink::new_idle();
                sink.append(rodio::buffer::SamplesBuffer::new(
                    1,
                    48000,
                    vec![0.5_f32; 8],
                ));
                Ok(sink)
            })
            .unwrap());
        assert_eq!(voices.active.len(), MAX_ACTIVE_VOICES);
    }

    #[test]
    fn a_destination_created_during_validation_is_not_replaced() {
        let root = std::env::temp_dir().join(format!("pack-race-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dest = root.join("candidate");
        let result = write_new_pack(&dest, None, false, |scratch| {
            std::fs::write(scratch.join("private"), b"unpublished")?;
            std::fs::create_dir(&dest)?;
            std::fs::write(dest.join("marker"), b"late writer")?;
            Ok(0)
        });
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("without replacing"));
        assert_eq!(std::fs::read(dest.join("marker")).unwrap(), b"late writer");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pick_handles_an_empty_bank_and_stays_in_range() {
        assert!(pick::<u8>(&[], 42).is_none());
        let bank = vec![vec![1u8], vec![2u8], vec![3u8]];
        for seed in [0u64, 1, 7, u64::MAX, 0x9E3779B97F4A7C15] {
            let got = pick(&bank, seed).unwrap();
            assert!(bank.iter().any(|b| b.as_slice() == got));
        }
        assert_eq!(pick(&bank, 99), pick(&bank, 99), "deterministic for a seed");
    }

    #[test]
    fn pick_uses_every_sound_in_a_bank_over_many_seeds() {
        let bank = vec![vec![1u8], vec![2u8], vec![3u8], vec![4u8]];
        let mut seen = [false; 4];
        for seed in 0..2000u64 {
            seen[(pick(&bank, seed).unwrap()[0] - 1) as usize] = true;
        }
        assert!(seen.iter().all(|&s| s), "{seen:?}");
    }

    #[test]
    fn predecoded_playbacks_share_samples_but_have_independent_cursors() {
        let bytes = include_bytes!("../assets/mouse-left.wav").as_slice();
        let sound = PcmSound::decode(std::io::Cursor::new(bytes)).unwrap();
        let mut first = sound.source();
        let mut second = sound.source();

        assert!(Arc::ptr_eq(&first.sound.samples, &second.sound.samples));
        assert_eq!(first.channels(), sound.channels);
        assert_eq!(first.sample_rate(), sound.sample_rate);
        assert!(first.total_duration().unwrap() > Duration::ZERO);
        let initial = first.next().unwrap();
        assert_eq!(first.cursor, 1);
        assert_eq!(second.cursor, 0);
        assert_eq!(second.next(), Some(initial));
        assert_eq!(first.count(), sound.samples.len() - 1);
        assert_eq!(second.count(), sound.samples.len() - 1);
    }

    #[test]
    fn corrupt_clips_are_rejected_before_playback() {
        let bad = std::io::Cursor::new(b"not a valid sound file".as_slice());
        assert!(PcmSound::decode(bad).is_err());
    }

    #[test]
    fn speed_jitter_stays_within_two_percent() {
        for seed in (0..5000u64).map(|i| i.wrapping_mul(0x1234_5678_9ABC_DEF1)) {
            let j = jitter_speed(seed);
            assert!((0.98..=1.02).contains(&j), "{j}");
        }
    }
}
