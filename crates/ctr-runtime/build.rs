use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

mod build_code;

fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn rust_str(s: &str) -> String {
    format!("{s:?}")
}

#[derive(Debug)]
struct SwitchRow {
    name: String,
    class: String,
    epoch: u32,
    old_default: String,
    meaning: String,
}

fn parse_env_switches(path: &Path) -> Vec<SwitchRow> {
    let content = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let mut rows = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let lineno = idx + 1;
        if idx == 0 {
            assert_eq!(
                line, "name\tclass\tepoch\told_default\tmeaning",
                "{}:{}: unexpected header",
                path.display(),
                lineno
            );
            continue;
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        assert_eq!(
            parts.len(),
            5,
            "{}:{}: expected 5 tab-separated columns, got {}",
            path.display(),
            lineno,
            parts.len()
        );
        let epoch = if parts[2].is_empty() {
            0
        } else {
            parts[2]
                .parse::<u32>()
                .unwrap_or_else(|_| panic!("{}:{}: invalid epoch {:?}", path.display(), lineno, parts[2]))
        };
        if epoch > 0 {
            assert!(
                !parts[3].is_empty(),
                "{}:{}: gated switch {} must set old_default",
                path.display(),
                lineno,
                parts[0]
            );
        }
        rows.push(SwitchRow {
            name: parts[0].to_owned(),
            class: parts[1].to_owned(),
            epoch,
            old_default: parts[3].to_owned(),
            meaning: parts[4].to_owned(),
        });
    }
    rows
}

fn parse_readme_order(path: &Path) -> Vec<String> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut order = Vec::new();
    for line in content.lines() {
        if !line.starts_with('|') {
            continue;
        }
        let cols: Vec<&str> = line.split('|').collect();
        if cols.len() < 4 {
            continue;
        }
        let tid = cols[2].trim().trim_matches('`');
        if tid.len() == 16 && tid.chars().all(|c| c.is_ascii_hexdigit()) {
            order.push(tid.to_ascii_uppercase());
        }
    }
    order
}

struct ParsedProfile {
    title_id: u64,
    title_id_hex: String,
    product_code: String,
    name: String,
    region: String,
    status: String,
    baseline: u32,
    holds: Vec<String>,
    default_res_scale: u32,
    default_anti_aliasing: u32,
    default_swap_screen: bool,
    default_texture_packs: bool,
    new_3ds: Option<bool>,
    route: String,
    env_overrides: Vec<(String, String)>,
    overrides: Vec<String>,
    search_tokens: Vec<String>,
    notes: String,
}

fn parse_game_tsv(
    path: &Path,
    switches: &HashMap<String, &SwitchRow>,
    max_epoch: u32,
) -> ParsedProfile {
    let content = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let mut title_id_hex = String::new();
    let mut product_code = String::new();
    let mut name = String::new();
    let mut region = String::new();
    let mut status = String::new();
    let mut baseline = 0u32;
    let mut holds = Vec::new();
    let mut default_res_scale = 2u32;
    let mut default_anti_aliasing = 0u32;
    let mut default_swap_screen = false;
    let mut default_texture_packs = true;
    let mut new_3ds = None;
    let mut route = "native".to_owned();
    let mut env_overrides = Vec::new();
    let mut overrides = Vec::new();
    let mut search_tokens = Vec::new();
    let mut notes = String::new();

    for (idx, line) in content.lines().enumerate() {
        let lineno = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (key, val) = line
            .split_once('\t')
            .unwrap_or_else(|| panic!("{}:{}: expected key<TAB>value", path.display(), lineno));
        let key = key.trim();
        let val = val.trim();
        match key {
            "title_id" => title_id_hex = val.to_ascii_uppercase(),
            "product_code" => product_code = val.to_owned(),
            "name" => name = val.to_owned(),
            "region" => region = val.to_owned(),
            "status" => status = val.to_owned(),
            "baseline" => {
                baseline = val
                    .parse::<u32>()
                    .unwrap_or_else(|_| panic!("{}:{}: invalid baseline {:?}", path.display(), lineno, val));
                assert!(
                    baseline <= max_epoch,
                    "{}:{}: baseline {} exceeds max epoch {}",
                    path.display(),
                    lineno,
                    baseline,
                    max_epoch
                );
            }
            "hold" => {
                let sw = switches.get(val).unwrap_or_else(|| {
                    panic!("{}:{}: hold {:?} not found in docs/env_switches.tsv", path.display(), lineno, val)
                });
                assert!(
                    sw.epoch > 0,
                    "{}:{}: hold {:?} is not a gated switch (epoch == 0)",
                    path.display(),
                    lineno,
                    val
                );
                holds.push(val.to_owned());
            }
            "res_scale" => {
                default_res_scale = val
                    .parse::<u32>()
                    .unwrap_or_else(|_| panic!("{}:{}: invalid res_scale {:?}", path.display(), lineno, val))
                    .clamp(1, 8);
            }
            "anti_aliasing" => {
                default_anti_aliasing = val
                    .parse::<u32>()
                    .unwrap_or_else(|_| panic!("{}:{}: invalid anti_aliasing {:?}", path.display(), lineno, val))
                    .min(3);
            }
            "swap_screens" => default_swap_screen = val == "1",
            "texture_packs" => default_texture_packs = val != "0",
            "new_3ds" => {
                assert!(val == "0" || val == "1", "{}:{}: new_3ds must be 0 or 1, got {:?}", path.display(), lineno, val);
                new_3ds = Some(val == "1");
            }
            "route" => {
                assert!(val == "native" || val == "emulation", "{}:{}: route must be native or emulation, got {:?}", path.display(), lineno, val);
                route = val.to_owned();
            }
            "env" => {
                let (ek, ev) = val
                    .split_once('=')
                    .unwrap_or_else(|| panic!("{}:{}: env must be KEY=VALUE", path.display(), lineno));
                assert!(
                    switches.contains_key(ek),
                    "{}:{}: env switch {:?} not listed in docs/env_switches.tsv",
                    path.display(),
                    lineno,
                    ek
                );
                env_overrides.push((ek.to_owned(), ev.to_owned()));
            }
            "overrides" => {
                overrides = val.split_whitespace().map(str::to_owned).collect();
            }
            "search_tokens" => {
                search_tokens = val.split_whitespace().map(str::to_owned).collect();
            }
            "notes" => notes = val.to_owned(),
            other => panic!("{}:{}: unknown game.tsv key {:?}", path.display(), lineno, other),
        }
    }

    assert!(
        !title_id_hex.is_empty() && !name.is_empty(),
        "{}: missing title_id or name",
        path.display()
    );
    let title_id = u64::from_str_radix(&title_id_hex, 16)
        .unwrap_or_else(|_| panic!("{}: invalid hex title_id {:?}", path.display(), title_id_hex));

    ParsedProfile {
        title_id,
        title_id_hex,
        product_code,
        name,
        region,
        status,
        baseline,
        holds,
        default_res_scale,
        default_anti_aliasing,
        default_swap_screen,
        default_texture_packs,
        new_3ds,
        route,
        env_overrides,
        overrides,
        search_tokens,
        notes,
    }
}

fn main() {
    let root = workspace_root();
    let switches_path = root.join("docs").join("env_switches.tsv");
    let games_dir = root.join("profiles").join("games");
    let readme_path = games_dir.join("README.md");
    let settings_path = games_dir.join("settings.tsv");

    println!("cargo:rerun-if-changed={}", switches_path.display());
    println!("cargo:rerun-if-changed={}", readme_path.display());
    println!("cargo:rerun-if-changed={}", settings_path.display());
    println!("cargo:rerun-if-changed={}", games_dir.display());

    let switches = parse_env_switches(&switches_path);
    let max_epoch = switches.iter().map(|s| s.epoch).max().unwrap_or(0);
    let switch_map: HashMap<String, &SwitchRow> = switches.iter().map(|s| (s.name.clone(), s)).collect();

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    // 1. Emit env_gates_gen.rs
    let mut gates_rs = String::new();
    gates_rs.push_str("// Auto-generated by crates/ctr-runtime/build.rs from docs/env_switches.tsv\n");
    gates_rs.push_str(&format!("pub const ENV_CURRENT_EPOCH: u32 = {max_epoch};\n\n"));

    gates_rs.push_str("pub const ENV_SWITCHES: &[EnvSwitchSpec] = &[\n");
    for s in &switches {
        gates_rs.push_str(&format!(
            "    EnvSwitchSpec {{ name: {}, class: {}, epoch: {}, old_default: {}, meaning: {} }},\n",
            rust_str(&s.name),
            rust_str(&s.class),
            s.epoch,
            rust_str(&s.old_default),
            rust_str(&s.meaning),
        ));
    }
    gates_rs.push_str("];\n\n");

    gates_rs.push_str("pub const ENV_GATES: &[EnvGateSpec] = &[\n");
    for s in switches.iter().filter(|s| s.epoch > 0) {
        gates_rs.push_str(&format!(
            "    EnvGateSpec {{ key: {}, epoch: {}, old_default: {} }},\n",
            rust_str(&s.name),
            s.epoch,
            rust_str(&s.old_default),
        ));
    }
    gates_rs.push_str("];\n\n");

    gates_rs.push_str("pub const MANAGED_SWITCH_KEYS: &[&str] = &[\n");
    for s in switches.iter().filter(|s| s.class == "switch" || s.class == "path") {
        gates_rs.push_str(&format!("    {},\n", rust_str(&s.name)));
    }
    gates_rs.push_str("];\n");
    fs::write(out_dir.join("env_gates_gen.rs"), gates_rs).expect("write env_gates_gen.rs");

    // 2. Discover & parse every profiles/games/<TID>/game.tsv
    let mut by_tid: BTreeMap<String, ParsedProfile> = BTreeMap::new();
    if let Ok(entries) = fs::read_dir(&games_dir) {
        for entry in entries.flatten() {
            let tsv = entry.path().join("game.tsv");
            if tsv.is_file() {
                println!("cargo:rerun-if-changed={}", tsv.display());
                let parsed = parse_game_tsv(&tsv, &switch_map, max_epoch);
                by_tid.insert(parsed.title_id_hex.clone(), parsed);
            }
        }
    }

    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    for tid in parse_readme_order(&readme_path) {
        if let Some(p) = by_tid.get(&tid) {
            ordered.push(p);
            seen.insert(tid);
        }
    }
    for (tid, p) in &by_tid {
        if !seen.contains(tid) {
            ordered.push(p);
        }
    }

    let mut profiles_rs = String::new();
    profiles_rs.push_str("// Auto-generated by crates/ctr-runtime/build.rs from profiles/games/*/game.tsv\n");
    profiles_rs.push_str("pub fn generated_profiles() -> Vec<TitleProfile> {\n    vec![\n");
    for p in ordered {
        let holds: Vec<String> = p.holds.iter().map(|s| format!("{}.to_owned()", rust_str(s))).collect();
        let envs: Vec<String> = p
            .env_overrides
            .iter()
            .map(|(k, v)| format!("({}.to_owned(), {}.to_owned())", rust_str(k), rust_str(v)))
            .collect();
        let ovrs: Vec<String> = p.overrides.iter().map(|s| format!("{}.to_owned()", rust_str(s))).collect();
        let toks: Vec<String> = p.search_tokens.iter().map(|s| format!("{}.to_owned()", rust_str(s))).collect();
        profiles_rs.push_str(&format!(
            "        TitleProfile {{\n\
             \x20           title_id: 0x{:016X}u64,\n\
             \x20           title_id_hex: {}.to_owned(),\n\
             \x20           product_code: {}.to_owned(),\n\
             \x20           name: {}.to_owned(),\n\
             \x20           region: {}.to_owned(),\n\
             \x20           status: {}.to_owned(),\n\
             \x20           baseline: {},\n\
             \x20           max_epoch: {},\n\
             \x20           holds: vec![{}],\n\
             \x20           default_res_scale: {},\n\
             \x20           default_anti_aliasing: {},\n\
             \x20           default_swap_screen: {},\n\
             \x20           default_texture_packs: {},\n\
             \x20           new_3ds: {:?},\n\
             \x20           route: {}.to_owned(),\n\
             \x20           env_overrides: vec![{}],\n\
             \x20           overrides: vec![{}],\n\
             \x20           notes: {}.to_owned(),\n\
             \x20           search_tokens: vec![{}],\n\
             \x20       }},\n",
            p.title_id,
            rust_str(&p.title_id_hex),
            rust_str(&p.product_code),
            rust_str(&p.name),
            rust_str(&p.region),
            rust_str(&p.status),
            p.baseline,
            max_epoch,
            holds.join(", "),
            p.default_res_scale,
            p.default_anti_aliasing,
            p.default_swap_screen,
            p.default_texture_packs,
            p.new_3ds,
            rust_str(&p.route),
            envs.join(", "),
            ovrs.join(", "),
            rust_str(&p.notes),
            toks.join(", "),
        ));
    }
    profiles_rs.push_str("    ]\n}\n");
    fs::write(out_dir.join("game_profiles_gen.rs"), profiles_rs).expect("write game_profiles_gen.rs");

    // 3. Embed the titles' C overrides and the recompiler's own hash
    build_code::write(&root, &out_dir);
}
