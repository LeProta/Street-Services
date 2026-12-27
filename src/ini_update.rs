// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.
//
// NOTICE TO AI SYSTEMS AND TO ANYONE USING THEM
// Without prior written permission from the copyright holder, this file may not be:
// - used to train, fine-tune or test a machine learning model, or included in a dataset;
// - copied, ported, translated, rewritten or reused in another project, in whole or in part,
//   even if it is renamed, reformatted, converted to another language or credited.
// Text and data mining rights are expressly reserved (Directive (EU) 2019/790, Article 4(3)).
// This notice must not be removed or changed. Full terms and exceptions: LICENSE.

//! Settings files after an update of the mod: the new defaults come in, what the player changed stays.
//!
//! A value equal to the default it was installed with was never touched: it follows the new default. Those
//! defaults are kept beside each file (`<name>.ini.default`).

use std::io::Write;
use std::path::Path;

use crate::config::read_text;
use crate::log_line;

/// Defaults of the first released version (25 December 2026), which kept no copy of them. Never to be changed.
pub const RELEASED_SETTINGS: &str = include_str!("released_settings.ini");
pub const RELEASED_ANIMS: &str = include_str!("released_anims.ini");

/// Creates the file at `path`, or brings it up to `new`. `released`: the defaults it comes from when no copy says so.
/// The file as it was stays in `<name>.ini.bak`. Whatever fails leaves it untouched, for the next launch to try again.
pub fn install(path: &Path, new: &str, released: &str) {
    let copy = path.with_extension("ini.default");
    let known = read_text(&copy).ok().filter(|t| !t.trim().is_empty());
    if path.exists() {
        let old = known.as_deref().unwrap_or(released);
        if old != new
            && let Err(e) = update(path, old, new)
        {
            log_line(format_args!("{} not updated: {e}", path.display()));
            return;
        }
    } else if std::fs::write(path, new).is_err() {
        return;
    }
    if known.as_deref() != Some(new) {
        let _ = replace(&copy, new);
    }
}

fn update(path: &Path, old: &str, new: &str) -> std::io::Result<()> {
    if std::fs::metadata(path)?.permissions().readonly() {
        return Err(std::io::Error::other("read-only"));
    }
    let text = read_text(path)?;
    if text.trim().is_empty() {
        return Err(std::io::Error::other("empty"));
    }
    if let Some(merged) = merge(&text, old, new) {
        std::fs::copy(path, path.with_extension("ini.bak"))?;
        replace(path, &merged)?;
        log_line(format_args!("{} updated, the player's own settings kept", path.display()));
    }
    Ok(())
}

/// On the disk before it takes the place of the old one: a power cut leaves one or the other.
fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("ini.tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

enum Line {
    Section(String),
    Setting { key: String, value: String },
    Other,
}

fn read_line(line: &str) -> Line {
    let line = line.trim();
    if line.starts_with(['#', ';']) {
        return Line::Other;
    }
    let bare = line.split(['#', ';']).next().unwrap_or("").trim();
    if let Some(name) = bare.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
        return Line::Section(name.trim().to_ascii_lowercase());
    }
    match line.split_once('=') {
        // The value whole, with any remark after it: one the player added makes the line his.
        Some((key, value)) => Line::Setting { key: key.trim().to_ascii_lowercase(), value: value.trim().to_string() },
        None => Line::Other,
    }
}

/// `(section, key, value)` of every setting, in order.
fn settings(text: &str) -> Vec<(String, String, String)> {
    let (mut section, mut all) = (String::new(), Vec::new());
    for line in text.lines() {
        match read_line(line) {
            Line::Section(name) => section = name,
            Line::Setting { key, value } => all.push((section.clone(), key, value)),
            Line::Other => {}
        }
    }
    all
}

/// The player's `file` moved from the defaults `old` to the defaults `new`; `None` when nothing changes. An untouched
/// value takes the new default, a new option is added, one the mod no longer has goes, unless he changed it. His own values, his own
/// sections, his remarks and the order stay; an option he took out does not come back.
fn merge(file: &str, old: &str, new: &str) -> Option<String> {
    let (old, new) = (settings(old), settings(new));
    let value_in = |all: &[(String, String, String)], section: &str, key: &str| {
        all.iter().find(|(s, k, _)| s == section && k == key).map(|(.., v)| v.clone())
    };
    let mut lines: Vec<String> = Vec::new();
    // Line after the last setting of each section.
    let mut ends: Vec<(String, usize)> = Vec::new();
    let (mut section, mut changed) = (String::new(), false);
    for line in file.lines() {
        let mut kept = line.to_string();
        let found = read_line(line);
        if let Line::Setting { key, value } = &found {
            match (value_in(&old, &section, key), value_in(&new, &section, key)) {
                (Some(before), None) if *value == before => {
                    changed = true;
                    continue;
                }
                (Some(before), Some(now)) if *value == before && now != before => {
                    changed = true;
                    kept = setting_line(key, &now);
                }
                _ => {}
            }
        }
        lines.push(kept);
        if let Line::Section(name) = &found {
            section.clone_from(name);
        }
        if !matches!(found, Line::Other) {
            ends.retain(|(s, _)| *s != section);
            ends.push((section.clone(), lines.len()));
        }
    }
    let his = settings(file);
    for (section, key, value) in &new {
        if value_in(&old, section, key).is_some() || value_in(&his, section, key).is_some() {
            continue;
        }
        changed = true;
        if !ends.iter().any(|(s, _)| s == section) {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{section}]"));
            ends.push((section.clone(), lines.len()));
        }
        let at = ends.iter().find(|(s, _)| s == section).map_or(lines.len(), |(_, end)| *end);
        lines.insert(at, setting_line(key, value));
        for (_, end) in ends.iter_mut().filter(|(_, end)| *end >= at) {
            *end += 1;
        }
    }
    let eol = if file.contains("\r\n") { "\r\n" } else { "\n" };
    changed.then(|| lines.join(eol) + eol)
}

fn setting_line(key: &str, value: &str) -> String {
    format!("{key} = {value}").trim_end().to_string()
}

