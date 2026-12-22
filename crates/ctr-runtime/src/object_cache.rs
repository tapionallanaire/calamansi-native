//! Objects kept from the last build of a game (after 3comp's code_cache.rs, MIT).
//!
//! Each is named by all it was compiled from: the C, every header the C reaches, and the compiler with
//! its flags. recomp3ds writes the same C for the same input, so the next build, after an app update or
//! one that was cut short, links what is unchanged and compiles the rest.

use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

const OBJECT_EXTENSION: &str = "o";
/// An object is written under this name and then renamed, so a kept one is never cut short.
const PARTIAL_SUFFIX: &str = ".partial";

/// Adds bytes with their length first, so two fields can't run into each other.
pub(crate) fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The headers a C file includes with quotes, in the order written. 3dsrecomp writes each on a line of
/// its own (`#include "functions.h"`).
fn quoted_includes(text: &str) -> Vec<&str> {
    text.lines()
        .filter_map(|line| line.trim_start().strip_prefix("#include")?.trim().strip_prefix('"')?.strip_suffix('"'))
        .collect()
}

/// One game's kept objects, in a folder of their own.
pub(crate) struct ObjectCache {
    dir: PathBuf,
}

/// Which sources a build links from the cache and which it compiles.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Each source's key (as in sources), none for one that is never kept: the overrides, which are
    /// small and written by hand, and a file whose headers aren't all in the generated folder.
    pub keys: Vec<Option<String>>,
    /// The sources to compile; the others' objects are linked in from the cache already.
    pub compile: Vec<String>,
}

impl ObjectCache {
    pub(crate) fn open(dir: &Path) -> Result<ObjectCache, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("The build cache folder {} can't be made: {e}", dir.display()))?;
        Ok(ObjectCache { dir: dir.to_owned() })
    }

    fn object(&self, key: &str) -> PathBuf {
        self.dir.join(key).with_extension(OBJECT_EXTENSION)
    }

    /// Keys every source (file names in generated, as 3dsrecomp lists them) and puts the kept object of
    /// each whose key is in the cache where the compiler would have written it (the source with ".o").
    pub(crate) fn plan(&self, generated: &Path, sources: &[String], toolchain: &str) -> Result<Plan, String> {
        let mut headers = HeaderHashes { dir: generated, known: HashMap::new() };
        let mut keys = Vec::with_capacity(sources.len());
        let mut compile = Vec::new();
        for source in sources {
            let key = source_key(&mut headers, generated, source, toolchain)?;
            let reused = match &key {
                Some(key) if self.object(key).is_file() => {
                    let to = generated.join(source).with_extension(OBJECT_EXTENSION);
                    link_or_copy(&self.object(key), &to).map_err(|e| format!("{}: {e}", to.display()))?;
                    true
                }
                _ => false,
            };
            if !reused {
                compile.push(source.clone());
            }
            keys.push(key);
        }
        Ok(Plan { keys, compile })
    }

    /// Keeps the object the compiler wrote for source (a file name in generated) under its key, unless
    /// one is kept already. Called as each object is written, so that a build that ends early (Android
    /// ending the app for memory, a stop) leaves the next one only the rest to compile.
    pub(crate) fn keep_object(&self, generated: &Path, source: &str, key: &str) -> Result<(), String> {
        if self.object(key).is_file() {
            return Ok(());
        }
        let from = generated.join(source).with_extension(OBJECT_EXTENSION);
        let partial = self.dir.join(format!("{key}{PARTIAL_SUFFIX}"));
        link_or_copy(&from, &partial)
            .and_then(|()| std::fs::rename(&partial, self.object(key)))
            .map_err(|e| format!("keeping {} in the build cache: {e}", from.display()))
    }

    /// After a build linked: keeps the object of every keyed source and deletes the kept objects this
    /// build did not use, so the cache holds one build's objects.
    pub(crate) fn keep(&self, generated: &Path, sources: &[String], keys: &[Option<String>]) -> Result<(), String> {
        let mut used = BTreeSet::new();
        for (source, key) in sources.iter().zip(keys) {
            let Some(key) = key else { continue };
            used.insert(self.object(key));
            self.keep_object(generated, source, key)?;
        }
        let entries = std::fs::read_dir(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        for entry in entries {
            let path = entry.map_err(|e| format!("{}: {e}", self.dir.display()))?.path();
            if !used.contains(&path) {
                std::fs::remove_file(&path).map_err(|e| format!("removing {} from the build cache: {e}", path.display()))?;
            }
        }
        Ok(())
    }
}

/// A hard link (no copy) when the file system allows, else a copy. A file already at `to` is replaced.
fn link_or_copy(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(to) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::hard_link(from, to).or_else(|_| std::fs::copy(from, to).map(drop))
}

/// Each header's own hash and the headers it includes, read once per build: functions.h is included by
/// hundreds of files.
struct HeaderHashes<'a> {
    dir: &'a Path,
    /// none for a header that isn't in the folder (an include the compiler finds elsewhere)
    known: HashMap<String, Option<([u8; 32], Vec<String>)>>,
}

impl HeaderHashes<'_> {
    fn get(&mut self, name: &str) -> Result<Option<&([u8; 32], Vec<String>)>, String> {
        if !self.known.contains_key(name) {
            let path = self.dir.join(name);
            let read = if path.is_file() {
                let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                let includes = quoted_includes(&text).into_iter().map(str::to_owned).collect();
                Some((Sha256::digest(text.as_bytes()).into(), includes))
            } else {
                None
            };
            self.known.insert(name.to_owned(), read);
        }
        Ok(self.known[name].as_ref())
    }
}

/// A source's key: the toolchain, the source's name and text, and every header it reaches through quoted
/// includes. None for a source under hand/ (the overrides) or one that includes a header the folder
/// doesn't have: what such a file compiles to can't be told from the folder, so it always compiles.
fn source_key(headers: &mut HeaderHashes, generated: &Path, source: &str, toolchain: &str) -> Result<Option<String>, String> {
    if source.contains('/') || source.contains('\\') {
        return Ok(None);
    }
    let path = generated.join(source);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hash = Sha256::new();
    field(&mut hash, toolchain.as_bytes());
    field(&mut hash, source.as_bytes());
    field(&mut hash, text.as_bytes());
    // every header reached, each once, hashed in name order
    let mut reached = BTreeSet::new();
    let mut pending: Vec<String> = quoted_includes(&text).into_iter().map(str::to_owned).collect();
    while let Some(name) = pending.pop() {
        if !reached.insert(name.clone()) {
            continue;
        }
        let Some((_, includes)) = headers.get(&name)? else { return Ok(None) };
        pending.extend(includes.iter().cloned());
    }
    for name in &reached {
        let (digest, _) = headers.get(name)?.expect("reached headers were all found");
        field(&mut hash, name.as_bytes());
        hash.update(digest);
    }
    Ok(Some(hex(&hash.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLANG: &str = "clang 18";

    struct Build {
        root: PathBuf,
        dir: PathBuf,
        cache: ObjectCache,
        sources: Vec<String>,
    }

    impl Build {
        fn new(name: &str) -> Build {
            let root = std::env::temp_dir().join(format!("ctr-object-cache-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let dir = root.join("generated");
            std::fs::create_dir_all(dir.join("hand")).unwrap();
            let build = Build { cache: ObjectCache::open(&root.join("cache")).unwrap(), root, dir, sources: ["a.c", "b.c", "hand/o.c"].map(str::to_owned).to_vec() };
            build.write("recomp.h", "#include <stdint.h>\n");
            build.write("functions.h", "#include \"recomp.h\"\nint f;\n");
            build.write("a.c", "#include \"functions.h\"\nint a;\n");
            build.write("b.c", "#include \"recomp.h\"\nint b;\n");
            build.write("hand/o.c", "#include \"overrides.h\"\n");
            build
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.dir.join(name), text).unwrap();
        }

        /// Compiles what the plan says, as far as the first `limit` files, and says which. A build that
        /// got through all of them keeps its objects and drops the others.
        fn run(&self, toolchain: &str, limit: usize) -> Vec<String> {
            let plan = self.cache.plan(&self.dir, &self.sources, toolchain).unwrap();
            let done: Vec<String> = plan.compile.iter().take(limit).cloned().collect();
            for source in &done {
                std::fs::write(self.dir.join(source).with_extension("o"), format!("object of {source}")).unwrap();
                let at = self.sources.iter().position(|s| s == source).unwrap();
                if let Some(key) = &plan.keys[at] {
                    self.cache.keep_object(&self.dir, source, key).unwrap();
                }
            }
            if done.len() == plan.compile.len() {
                self.cache.keep(&self.dir, &self.sources, &plan.keys).unwrap();
            }
            for source in &self.sources {
                let _ = std::fs::remove_file(self.dir.join(source).with_extension("o"));
            }
            done
        }
    }

    impl Drop for Build {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn only_what_changed_compiles_again() {
        let build = Build::new("changed");
        assert_eq!(build.run(CLANG, 9), ["a.c", "b.c", "hand/o.c"]);
        assert_eq!(build.run(CLANG, 9), ["hand/o.c"], "overrides always compile");
        build.write("b.c", "#include \"recomp.h\"\nint b2;\n");
        assert_eq!(build.run(CLANG, 9), ["b.c", "hand/o.c"]);
        build.write("functions.h", "#include \"recomp.h\"\nint g;\n");
        assert_eq!(build.run(CLANG, 9), ["a.c", "hand/o.c"]);
        build.write("recomp.h", "#include <stdint.h>\n#define X\n");
        assert_eq!(build.run(CLANG, 9), ["a.c", "b.c", "hand/o.c"], "reached through functions.h too");
        assert_eq!(build.run("clang 19", 9), ["a.c", "b.c", "hand/o.c"]);
        // only the last build's objects stay
        assert_eq!(std::fs::read_dir(&build.cache.dir).unwrap().count(), 2);
    }

    #[test]
    fn a_build_cut_short_goes_on_where_it_stopped() {
        let build = Build::new("cut");
        assert_eq!(build.run(CLANG, 1), ["a.c"]);
        std::fs::write(build.cache.dir.join(format!("half{PARTIAL_SUFFIX}")), "x").unwrap();
        assert_eq!(build.run(CLANG, 9), ["b.c", "hand/o.c"]);
        assert_eq!(std::fs::read_dir(&build.cache.dir).unwrap().count(), 2, "the partial object is gone");
    }
}
