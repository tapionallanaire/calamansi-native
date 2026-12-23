# Calamansi Native — Agent & Contributor Notes

## Switch Registry & Per-Game Profile Baselines

Calamansi Native uses a Peanuts-style per-game profile and epoch-gated switch system so shared engine/runtime optimizations are never blindly applied to untested 3DS titles, and every runtime switch is visible in one canonical table:

1. **Switch registry (`docs/env_switches.tsv`)**:
   - Every `CALAMANSI_*` and `ZAKURO_*` variable read anywhere in `crates/`, `engine/` or `backend/` MUST be listed in `docs/env_switches.tsv` (5 tab-separated columns: `name`, `class`, `epoch`, `old_default`, `meaning`, sorted alphabetically, LF line endings).
   - Inspect all switches at any time via `python tools/check_profiles.py --list-switches`.
2. **Gating shared default changes**:
   - Never silently flip a shared default in `crates/ctr-runtime/` or `engine/` for all titles.
   - Assign the next integer `epoch` and its `old_default` on the switch's row in `docs/env_switches.tsv` (with `class=switch`).
   - `crates/ctr-runtime/build.rs` compiles `docs/env_switches.tsv` and every `profiles/games/*/game.tsv` directly into `env_gates_gen.rs` and `game_profiles_gen.rs` at build time.
   - Resolve switches via `ctr_runtime::gates::apply_profile_env()` (precedence: explicit override > profile `env KEY=VALUE` > gate `old_default` when `baseline < epoch` or `hold KEY` > shared runtime default).
3. **Per-game profiles (`profiles/games/<TITLE_ID>/game.tsv`)**:
   - Each title tracks its verified `baseline <N>` (default `0` for untested titles so they stay safely on pre-epoch `old_default` values until tested on real hardware).
   - If a specific gated switch regresses one title after bumping its `baseline`, keep `baseline <N>` and add `hold<TAB><SWITCH_NAME>` in that title's `game.tsv`.
   - For title-specific non-default behavior (for example `ZAKURO_GPU_SHADERS=1` or `ZAKURO_WAIT_FOR_SHADERS=1`), add `env<TAB>KEY=VALUE` in that title's `game.tsv` rather than adding per-title branches in shared code.
   - `route<TAB>emulation` sends a title that native play can't run yet to emulation although it has a profile. The default is `route<TAB>native`.
4. **Validation before commits / builds**:
   - Run `python tools/check_profiles.py --gates` to verify all switches, profile TSVs, LF line endings, and code `env::var` coverage.
   - Run `cargo test -p ctr-runtime` to verify gate precedence and profile parsing.
