//! Read-only parsing and diagnostics for a saved or candidate configuration.

use crate::config::{Category, Config};
use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const MAX_PROFILE_BYTES: u64 = 64 * 1024;

pub fn read_profile(path: &Path, optional: bool) -> Result<Option<String>> {
    // Inspect the pinned inode before opening it for data I/O. A profile
    // pointing at a FIFO, tty or device must not cause an open/read on it.
    let inode = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)
    {
        Ok(inode) => inode,
        Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("find profile configuration"),
    };
    let metadata = inode.metadata().context("inspect profile configuration")?;
    anyhow::ensure!(metadata.is_file(), "profile is not a regular file");
    anyhow::ensure!(
        metadata.len() <= MAX_PROFILE_BYTES,
        "profile exceeds the 64 KiB limit"
    );
    let mut bytes = Vec::new();
    File::open(format!("/proc/self/fd/{}", inode.as_raw_fd()))
        .context("open profile configuration")?
        .take(MAX_PROFILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("read profile configuration")?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_PROFILE_BYTES,
        "profile exceeds the 64 KiB limit"
    );
    Ok(Some(
        String::from_utf8(bytes).context("profile must be UTF-8")?,
    ))
}

pub fn parse_error(err: toml::de::Error) -> anyhow::Error {
    // The parser's detailed message can contain actual values, such as device
    // paths. Return a useful location without echoing the profile contents.
    match err.span() {
        Some(span) => anyhow::anyhow!(
            "invalid profile TOML or setting type near byte {}",
            span.start
        ),
        None => anyhow::anyhow!("invalid profile TOML or setting type"),
    }
}

fn source(values: &toml::Table, key: &str) -> &'static str {
    if values.contains_key(key) {
        "profile"
    } else {
        "default"
    }
}

/// Explain exactly what a profile would mean without resolving its device or WAV paths.
pub fn inspect(candidate: Option<&Path>, strict: bool) -> Result<()> {
    let saved = Config::config_path();
    let text = read_profile(candidate.unwrap_or(&saved), candidate.is_none())?;
    let mode = match (candidate.is_some(), text.is_some()) {
        (true, _) => "candidate (not activated)",
        (false, true) => "saved settings (not daemon status)",
        (false, false) => "built-in defaults (no saved config)",
    };
    let values: toml::Table = match text {
        Some(text) => toml::from_str(&text).map_err(parse_error)?,
        None => toml::Table::new(),
    };
    let raw: Config = toml::Value::Table(values.clone())
        .try_into()
        .map_err(parse_error)?;
    let settings = raw.clone().sanitized();
    let default_values = toml::Value::try_from(Config::default())?;
    let default_keys = default_values
        .as_table()
        .context("read default setting names")?;

    println!("profile: {mode}");
    println!(
        "enabled: {} ({})",
        settings.enabled,
        source(&values, "enabled")
    );
    println!(
        "mouse-enabled: {} ({})",
        settings.mouse_enabled,
        source(&values, "mouse_enabled")
    );
    println!(
        "input selection: {} (not probed)",
        if settings.device.is_empty() {
            "automatic"
        } else {
            "explicit path"
        }
    );

    let mut warnings = 0;
    for key in values.keys().filter(|key| !default_keys.contains_key(*key)) {
        warnings += 1;
        println!("WARNING: unknown setting ignored by playback: {key:?}");
    }
    for (key, original, effective) in [
        ("volume", raw.volume, settings.volume),
        ("normal_volume", raw.normal_volume, settings.normal_volume),
        ("space_volume", raw.space_volume, settings.space_volume),
        ("enter_volume", raw.enter_volume, settings.enter_volume),
        (
            "modifier_volume",
            raw.modifier_volume,
            settings.modifier_volume,
        ),
        ("mouse_volume", raw.mouse_volume, settings.mouse_volume),
    ] {
        let origin = if original.is_finite() {
            source(&values, key)
        } else {
            warnings += 1;
            println!("WARNING: {key} is not finite; using its built-in default");
            "default (non-finite override)"
        };
        if original.is_finite() && !(0.0..=1.0).contains(&original) {
            warnings += 1;
            println!("WARNING: {key} outside nominal 0–1 range; combined playback gain is clamped");
        }
        println!("{key}: {effective:.3} ({origin})");
    }
    for (name, category) in [
        ("normal", Category::Normal),
        ("space", Category::Space),
        ("enter", Category::Enter),
        ("modifier", Category::Modifier),
        ("mouse", Category::MouseLeft),
    ] {
        println!(
            "effective {name} gain: {:.3}",
            settings.playback_gain(category)
        );
    }
    for key in [
        "normal_sound",
        "space_sound",
        "enter_sound",
        "modifier_sound",
        "mouse_left_sound",
        "mouse_middle_sound",
        "mouse_right_sound",
    ] {
        let description =
            values
                .get(key)
                .and_then(toml::Value::as_str)
                .map_or("default", |value| {
                    if Path::new(value).is_absolute() {
                        "profile (absolute path)"
                    } else if value.is_empty() {
                        "profile (empty)"
                    } else {
                        "profile (relative path)"
                    }
                });
        println!("{key}: {description}");
    }
    println!("{warnings} warning(s); no sound files or devices were opened");
    anyhow::ensure!(
        !strict || warnings == 0,
        "profile validation reported warnings"
    );
    Ok(())
}
