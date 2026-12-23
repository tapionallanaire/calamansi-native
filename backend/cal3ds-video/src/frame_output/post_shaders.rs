// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-frame-output`: the post-processing shaders of the user, and where RetroArch's presets are.

use cal3ds_common::files;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};

/// The folder of the shaders, made if it is not there.
fn shader_dir(folder: &Path, anaglyph: bool) -> PathBuf {
    let dir = if anaglyph { folder.join("anaglyph") } else { folder.to_owned() };
    if !files::is_dir(&dir)
        && let Err(error) = files::create_dir_all(&dir)
    {
        log::error!(target: "Render", "Cannot make {}: {error}", dir.display());
    }
    dir
}

/// The name of a shader file without its ending, which is `.glsl` in any case.
fn shader_name(file_name: &str) -> Option<&str> {
    let (name, ending) = file_name.rsplit_once('.')?;
    ending.eq_ignore_ascii_case("glsl").then_some(name)
}

/// Names of the shaders in the user's folder (`UserPath::Shader`), or in `anaglyph` below it, sorted and without `.glsl`.
pub fn post_shader_list(folder: &Path, anaglyph: bool) -> Vec<String> {
    let dir = shader_dir(folder, anaglyph);
    let mut names: Vec<_> = files::list(&dir)
        .unwrap_or_default()
        .iter()
        .filter(|file| !files::is_dir(&dir.join(file)))
        .filter_map(|file| shader_name(file).map(str::to_owned))
        .collect();
    names.sort_unstable();
    names
}

/// The text of a shader as the file has it, without the header that a renderer puts before it. `None` if there is no
/// such shader, or nothing in it.
pub fn post_shader_source(folder: &Path, name: &str, anaglyph: bool) -> Option<String> {
    let dir = shader_dir(folder, anaglyph);
    // The folder is looked through, as the ending may be written in any case.
    let file = files::list(&dir)
        .ok()?
        .into_iter()
        .find(|file| shader_name(file) == Some(name) && !files::is_dir(&dir.join(file)))?;
    let text = files::read(&dir.join(file)).ok()?;
    (!text.is_empty()).then(|| String::from_utf8_lossy(&text).into_owned())
}

static PRESET_FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Sets the folder that libretro's shader pack is in. It is read with plain file calls, so it is a path of the host: the
/// app on Android gives its own files folder. An empty path is the default again.
pub fn set_shader_preset_folder(folder: PathBuf) {
    *PRESET_FOLDER.lock() = Some(folder).filter(|folder| !folder.as_os_str().is_empty());
}

/// The folder that `Settings::shader_preset` is relative to: `slang` in the user's shader folder if nobody set one.
pub fn shader_preset_folder(folder: &Path) -> PathBuf {
    PRESET_FOLDER.lock().clone().unwrap_or_else(|| folder.join("slang"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn shaders_are_found_whatever_the_case_of_their_ending() {
        let folder = std::env::temp_dir().join(format!("cal3ds-shaders-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);

        // Both folders are made.
        assert!(post_shader_list(&folder, false).is_empty());
        assert!(post_shader_list(&folder, true).is_empty());
        assert!(folder.join("anaglyph").is_dir());

        for (file, text) in [
            ("b.glsl", "b\r\n"),
            ("a.v2.GLSL", "a"),
            ("Z.GlSl", "z"),
            ("empty.glsl", ""),
            ("readme.txt", "no"),
            ("glsl", "no"),
            ("c.glsl.bak", "no"),
            ("anaglyph/red.glsl", "red"),
        ] {
            fs::write(folder.join(file), text).unwrap();
        }
        fs::create_dir(folder.join("folder.glsl")).unwrap();

        assert_eq!(post_shader_list(&folder, false), ["Z", "a.v2", "b", "empty"]);
        assert_eq!(post_shader_list(&folder, true), ["red"]);
        let source = |name, anaglyph| post_shader_source(&folder, name, anaglyph);
        assert_eq!(source("a.v2", false).as_deref(), Some("a"));
        assert_eq!(source("b", false).as_deref(), Some("b\r\n"));
        assert_eq!(source("red", true).as_deref(), Some("red"));
        for name in ["red", "B", "a", "empty", "folder", "readme", "../b"] {
            assert_eq!(source(name, false), None, "{name}");
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn presets_have_a_folder_of_their_own() {
        let folder = Path::new("user/shaders");
        assert_eq!(shader_preset_folder(folder), folder.join("slang"));
        set_shader_preset_folder("app/files/slang".into());
        assert_eq!(shader_preset_folder(folder), Path::new("app/files/slang"));
        set_shader_preset_folder(PathBuf::new());
        assert_eq!(shader_preset_folder(folder), folder.join("slang"));
    }
}
