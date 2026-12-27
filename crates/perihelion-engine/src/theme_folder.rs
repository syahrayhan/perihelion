//! The `themes` folder of the data folder, as T3 Code's published themes: a
//! `<id>.json` saved there is a theme by itself, and `<id>.webp` (or png, jpg)
//! beside it is its background. The files are only read: Duplicate makes the
//! user's own copy.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::theme_file::{
    BACKGROUND_MAX_BYTES, CustomTheme, RESERVED_IDS, THEME_FILE_MAX_BYTES, parse_theme_file,
};
use crate::theme_palettes::THEME_COLOR_ROLES;
use crate::{Engine, Error, Result};

/// T3's cap on published themes.
const FILES_MAX: usize = 32;
const BACKGROUNDS: [&str; 4] = ["webp", "png", "jpg", "jpeg"];

/// Whether a theme file of this name can be published: T3's id rule.
pub fn is_published_theme_id(id: &str) -> bool {
    (1..=48).contains(&id.len())
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !RESERVED_IDS.contains(&id)
}

/// The file's bytes, when it is a plain file no larger than a theme may be.
fn read_capped(path: &Path) -> Option<String> {
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(THEME_FILE_MAX_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= THEME_FILE_MAX_BYTES).then_some(text)
}

/// Reads a published file, which may be T3's short form: `name`, `appearance`,
/// `canvas` and `accent`, with no version and no colours. Roles Perihelion does
/// not paint are left out.
fn parse_published(id: &str, text: &str) -> Option<CustomTheme> {
    let mut value: Value = serde_json::from_str(text).ok()?;
    let file = value.as_object_mut()?;
    file.entry("version").or_insert_with(|| 1.into());
    let known = |colors: &mut Value| {
        if let Some(colors) = colors.as_object_mut() {
            colors.retain(|role, _| THEME_COLOR_ROLES.contains(&role.as_str()));
        }
    };
    if let Some(variants) = file.get_mut("variants").and_then(Value::as_object_mut) {
        variants.values_mut().for_each(known);
    }
    let colors = file
        .entry("colors")
        .or_insert_with(|| Value::Object(Map::new()));
    known(colors);
    let empty = colors.as_object().is_some_and(Map::is_empty);
    if empty && file.contains_key("accent") {
        let canvas = file.get("canvas")?.clone();
        file.insert("colors".into(), serde_json::json!({ "canvas": canvas }));
    }
    let mut theme = parse_theme_file(&value).ok()?;
    theme.id = id.to_owned();
    theme.published = true;
    Some(theme)
}

impl Engine {
    pub fn themes_dir(&self) -> PathBuf {
        self.inner.data_dir.join("themes")
    }

    /// The themes in the folder, by id. A file that is not a theme is left out.
    pub(crate) fn published_themes(&self) -> Vec<CustomTheme> {
        let dir = self.themes_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let id = name.to_str()?.strip_suffix(".json")?;
                is_published_theme_id(id).then(|| id.to_owned())
            })
            .collect();
        ids.sort_unstable();
        ids.iter()
            .filter_map(|id| {
                let text = read_capped(&dir.join(format!("{id}.json")))?;
                let mut theme = parse_published(id, &text)?;
                theme.image = BACKGROUNDS
                    .iter()
                    .map(|extension| dir.join(format!("{id}.{extension}")))
                    .find(|path| {
                        std::fs::metadata(path)
                            .is_ok_and(|m| m.is_file() && m.len() <= BACKGROUND_MAX_BYTES)
                    });
                Some(theme)
            })
            .take(FILES_MAX)
            .collect()
    }

    /// Changes whenever a file in the themes folder does; to watch it with.
    pub fn themes_revision(&self) -> u64 {
        let mut files: Vec<_> = std::fs::read_dir(self.themes_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let meta = std::fs::metadata(entry.path()).ok()?;
                Some((entry.file_name(), meta.len(), meta.modified().ok()))
            })
            .collect();
        files.sort_unstable();
        let mut hash = DefaultHasher::new();
        files.hash(&mut hash);
        hash.finish()
    }

    /// Copies the theme file at `source` into the folder as `id`, else under
    /// its own name, and returns the id. Reads and writes files.
    ///
    /// # Errors
    /// Why it is not a theme to publish, in T3 Code's words.
    pub fn publish_theme_file(&self, source: &Path, id: Option<&str>) -> Result<String> {
        let shown = source.display();
        let invalid = |why: String| Error::Invalid(why);
        let meta = std::fs::metadata(source)
            .ok()
            .filter(std::fs::Metadata::is_file)
            .ok_or_else(|| invalid(format!("Could not read {shown}.")))?;
        if meta.len() > THEME_FILE_MAX_BYTES as u64 {
            return Err(invalid(format!(
                "{shown} is larger than {THEME_FILE_MAX_BYTES} bytes, which is more than a theme \
                 can publish."
            )));
        }
        let text =
            read_capped(source).ok_or_else(|| invalid(format!("Could not read {shown}.")))?;
        let stem = source.file_name().and_then(|name| name.to_str());
        let stem = stem.unwrap_or_default();
        let stem = match stem.len().checked_sub(5) {
            Some(at)
                if stem
                    .get(at..)
                    .is_some_and(|end| end.eq_ignore_ascii_case(".json")) =>
            {
                &stem[..at]
            }
            _ => stem,
        };
        let id = id.unwrap_or(stem);
        if parse_published("theme", &text).is_none() {
            return Err(invalid(format!(
                "{shown} is not a valid theme file. Use a theme exported from Perihelion, or a \
                 seeded file with name, appearance, canvas, and accent."
            )));
        }
        if !is_published_theme_id(id) {
            return Err(invalid(format!(
                "\"{id}\" is not a valid theme id (lowercase letters, digits, and hyphens; not an \
                 appearance keyword). Pass one with --id."
            )));
        }
        let dir = self.themes_dir();
        let failed = |_| {
            invalid(format!(
                "Could not publish the theme into {}.",
                dir.display()
            ))
        };
        std::fs::create_dir_all(&dir).map_err(failed)?;
        // Written beside it, then renamed, so the watcher never reads half.
        let staged = dir.join(format!(".{id}.staging-{}", std::process::id()));
        std::fs::write(&staged, text)
            .and_then(|()| std::fs::rename(&staged, dir.join(format!("{id}.json"))))
            .map_err(|error| {
                let _ = std::fs::remove_file(&staged);
                failed(error)
            })?;
        Ok(id.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_theme_file_is_a_theme_with_the_image_beside_it() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let empty = engine.themes_revision();
        let dir = engine.themes_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let short = r##"{"name":"Nightfall","appearance":"dark","canvas":"#1a1b26",
            "accent":"#7aa2f7","colors":{"error":"#f7768e","notOurs":"#000000"}}"##;
        std::fs::write(dir.join("nightfall.json"), short).unwrap();
        std::fs::write(dir.join("nightfall.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        for skipped in ["dark.json", "Bad Name.json", "broken.json"] {
            std::fs::write(
                dir.join(skipped),
                if skipped == "broken.json" { "{" } else { short },
            )
            .unwrap();
        }
        assert_ne!(engine.themes_revision(), empty);
        let themes = engine.custom_themes().unwrap();
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].id, "nightfall");
        assert!(themes[0].published && themes[0].dark.is_some());
        assert_eq!(themes[0].image, Some(dir.join("nightfall.png")));

        // Never kept in the database: the file is where it lives.
        engine.save_custom_themes(&themes).unwrap();
        std::fs::remove_file(dir.join("nightfall.json")).unwrap();
        assert!(engine.custom_themes().unwrap().is_empty());
    }

    #[test]
    fn a_theme_file_is_published_under_its_name_or_the_given_one() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("dusk.JSON");
        std::fs::write(
            &source,
            r##"{"name":"Dusk","appearance":"dark","colors":{"canvas":"#101010"}}"##,
        )
        .unwrap();
        assert_eq!(engine.publish_theme_file(&source, None).unwrap(), "dusk");
        assert_eq!(
            engine.publish_theme_file(&source, Some("late")).unwrap(),
            "late"
        );
        assert_eq!(engine.custom_themes().unwrap().len(), 2);
        let refused = engine.publish_theme_file(&source, Some("system"));
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .contains("not a valid theme id")
        );
        std::fs::write(&source, "[]").unwrap();
        let refused = engine.publish_theme_file(&source, None);
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .contains("not a valid theme file")
        );
    }
}
