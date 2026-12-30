//! Hex reloads settings.json itself. Keep its private/device-local fields in place;
//! only an explicit, recursively checked preference allowlist crosses machines.
use crate::portable_settings::{self, App, Operation, Paths, xdg};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

const HEX: App = App {
    name: "Hex",
    command: "hex-settings",
    allowlist: include_str!("hex-settings-allowlist.json"),
    special,
    check,
    export,
    normalize: normalize_modes,
};

pub fn run(action: Operation) -> Result<()> {
    let paths = Paths {
        live: xdg("XDG_DATA_HOME", ".local/share")?.join("hex/settings.json"),
        bundle: xdg("XDG_CONFIG_HOME", ".config")?.join("hex/portable-settings.json"),
        state: xdg("XDG_STATE_HOME", ".local/state")?.join("hex-settings"),
    };
    portable_settings::run(&HEX, &paths, action)
}

// An unset hotkey is null; vocabulary entries may be bare terms.
fn special(definition: &str, value: &Value) -> Option<Value> {
    match definition {
        "hotkey" if value.is_null() => Some(Value::Null),
        "vocabulary" if value.is_string() => Some(value.clone()),
        _ => None,
    }
}

fn check(selected: &Value) -> Result<()> {
    if let Some(model) = selected
        .pointer("/transcription/model")
        .and_then(Value::as_str)
    {
        ensure!(
            !model.contains(['/', '\\']) && !model.starts_with('.'),
            "local model paths are not portable"
        );
    }
    Ok(())
}

fn explicit_vocabulary(value: &mut Value) {
    value
        .as_object_mut()
        .expect("allowlisted vocabulary owner is an object")
        .entry("vocabulary")
        .or_insert_with(|| json!([]));
}

// Mode arrays are replaced whole, so omitted vocabulary means empty on both
// sides. Sparse object fields outside arrays still mean "leave unmanaged".
fn normalize_modes(value: &mut Value) {
    if let Some(modes) = value
        .pointer_mut("/dictation_processing/modes")
        .and_then(Value::as_array_mut)
    {
        for mode in modes {
            explicit_vocabulary(mode);
        }
    }
}

// Hex omits empty vocabulary on save. Export it explicitly so removing the
// last term propagates, and a subsequent Hex save still compares equal.
fn export(selected: &mut Value) {
    explicit_vocabulary(selected);
    if let Some(mode) = selected.pointer_mut("/dictation_processing/default_mode") {
        explicit_vocabulary(mode);
    }
    normalize_modes(selected);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portable_settings::{Plan, parse, read_optional, same_managed, write};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::Path,
    };

    fn execute(paths: &Paths, action: Operation) -> Result<()> {
        portable_settings::execute(&HEX, paths, action)
    }

    fn read(path: &Path) -> Result<Value> {
        parse(path, &fs::read(path)?)
    }

    #[test]
    fn excludes_credentials_paths_and_unknown_nested_fields() -> Result<()> {
        let value = json!({"ui_language":"en", "microphone":"private mic", "migrations":["local"],
            "meetings":{"enabled":false,"output_folder":"/private","calendar":{"connected":true,"remind":true}},
            "capture":{"routing":{"jevApiKey":"secret"},"enabled":true},
            "labs":{"live_text":true,"future_secret":"secret"}});
        assert_eq!(
            HEX.portable(&value)?,
            json!({"ui_language":"en", "meetings":{"enabled":false,"calendar":{"remind":true}},
            "capture":{"enabled":true},"labs":{"live_text":true}})
        );
        assert!(
            HEX.portable(&json!({"transcription":{"model":"/private/model"}}))
                .is_err()
        );
        assert!(
            HEX.portable(&json!({"labs":{"live_text":{"secret":"x"}}}))
                .is_err()
        );
        assert!(HEX.portable(&json!({"capture":null})).is_err());
        assert!(
            HEX.portable(&json!({"meetings":{"calendar":null}}))
                .is_err()
        );
        assert_eq!(
            HEX.portable(&json!({"raw_dictation_hotkey":null}))?,
            json!({"raw_dictation_hotkey":null})
        );
        assert!(
            HEX.portable(
                &json!({"dictation_processing":{"modes":[{"name":"x","api_key":"secret"}]}})
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn decisions_preserve_local_edits() -> Result<()> {
        let base = json!({"sound_effects":true});
        let local = json!({"sound_effects":false});
        let remote = json!({"sound_effects":true,"ui_language":"en"});
        assert_eq!(
            HEX.plan(&local, &base, Some(&base), true, false),
            Plan::Preserve
        );
        assert_eq!(
            HEX.plan(&local, &base, Some(&base), false, false),
            Plan::Capture
        );
        assert_eq!(
            HEX.plan(&base, &remote, Some(&base), true, false),
            Plan::Apply
        );
        assert_eq!(
            HEX.plan(&local, &remote, Some(&base), false, false),
            Plan::Merge
        );
        assert_eq!(
            HEX.plan(&local, &remote, Some(&base), true, true),
            Plan::Apply
        );
        assert_eq!(
            HEX.plan(&local, &local, Some(&base), true, false),
            Plan::Equal
        );
        assert_eq!(
            HEX.plan(&remote, &base, Some(&remote), true, false),
            Plan::Equal
        );
        let template = json!({"labs":{"live_text":true},"vocabulary":["Hex"]});
        let extra = json!({"labs":{"live_text":true,"unmanaged":false},"vocabulary":["Hex"]});
        assert!(same_managed(&extra, &template, &template));
        assert!(!same_managed(&json!({"labs":null}), &template, &template));
        assert!(!same_managed(&json!({"labs":{}}), &template, &template));
        assert!(!same_managed(
            &json!({"labs":{"live_text":true},"vocabulary":[]}),
            &template,
            &template
        ));
        Ok(())
    }

    #[test]
    fn edits_on_two_machines_merge_and_stay_capturable() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = Paths {
            live: root.path().join("settings.json"),
            bundle: root.path().join("portable.json"),
            state: root.path().to_path_buf(),
        };
        let sync = || Operation::Sync {
            dry_run: false,
            no_capture: true,
            force_apply: false,
            if_present: false,
        };
        let capture = || Operation::Capture { if_present: false };
        let settings = |language, sound, words| json!({"ui_language":language, "sound_effects":sound, "vocabulary":words});
        write(&paths.live, &settings("en", true, json!(["shared"])))?;
        execute(&paths, capture())?;
        write(
            &paths.live,
            &settings("fr", false, json!(["shared", "local"])),
        )?;
        write(
            &paths.bundle,
            &settings("de", true, json!(["shared", "remote"])),
        )?;
        execute(&paths, sync())?;
        let merged = settings("de", false, json!(["shared", "remote", "local"]));
        assert_eq!(read(&paths.live)?, merged);
        // Another sync changes nothing, and re-add still shares the local edits.
        execute(&paths, sync())?;
        assert_eq!(read(&paths.live)?, merged);
        execute(&paths, capture())?;
        assert_eq!(read(&paths.bundle)?, merged);

        // A capture keeps bundle changes that were never applied here.
        write(
            &paths.bundle,
            &settings("it", false, json!(["shared", "remote"])),
        )?;
        write(
            &paths.live,
            &settings("de", true, merged["vocabulary"].clone()),
        )?;
        execute(&paths, capture())?;
        assert_eq!(
            read(&paths.bundle)?,
            settings("it", true, json!(["shared", "remote"]))
        );
        Ok(())
    }

    #[test]
    fn capture_requires_live_settings_and_repairs_a_corrupt_baseline() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = Paths {
            live: root.path().join("settings.json"),
            bundle: root.path().join("portable.json"),
            state: root.path().to_path_buf(),
        };
        execute(&paths, Operation::Capture { if_present: true })?;
        assert!(!paths.bundle.exists());
        assert!(execute(&paths, Operation::Capture { if_present: false }).is_err());
        assert!(!paths.bundle.exists());
        let live = json!({"ui_language":"en"});
        write(&paths.live, &live)?;
        let checkpoint = paths.state.join("baseline.json");
        fs::write(&checkpoint, b"corrupt")?;
        execute(&paths, Operation::Capture { if_present: false })?;
        assert_eq!(read(&paths.bundle)?, HEX.live_preferences(&live)?);
        assert_eq!(read(&checkpoint)?, HEX.live_preferences(&live)?);
        assert!(read_optional(root.path()).is_err());
        Ok(())
    }

    #[test]
    fn round_trip_preserves_private_state_and_dry_run_writes_nothing() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = Paths {
            live: root.path().join("settings.json"),
            bundle: root.path().join("portable.json"),
            state: root.path().to_path_buf(),
        };
        let raw = json!({"ui_language":"fr","microphone":"local", "capture":{"routing":{"secret":"keep"}}});
        write(&paths.live, &raw)?;
        execute(&paths, Operation::Capture { if_present: false })?;
        write(&paths.bundle, &json!({"ui_language":"en","capture":{}}))?;
        let sync = |dry_run| Operation::Sync {
            dry_run,
            no_capture: true,
            force_apply: false,
            if_present: false,
        };
        execute(&paths, sync(true))?;
        assert_eq!(read(&paths.live)?, raw);
        execute(&paths, sync(false))?;
        assert_eq!(read(&paths.live)?["microphone"], "local");
        assert_eq!(read(&paths.live)?["capture"]["routing"]["secret"], "keep");
        assert_eq!(read(&paths.live)?["ui_language"], "en");
        assert_eq!(read(&paths.state.join("before-apply.json"))?, raw);
        let checkpoint = paths.state.join("baseline.json");
        let inode = fs::metadata(&checkpoint)?.ino();
        execute(&paths, sync(false))?;
        assert_eq!(fs::metadata(&checkpoint)?.ino(), inode);
        assert_eq!(
            fs::metadata(&paths.live)?.permissions().mode() & 0o777,
            0o600
        );
        Ok(())
    }

    #[test]
    fn cleared_vocabulary_syncs_and_survives_hex_omitting_empty_fields() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = Paths {
            live: root.path().join("settings.json"),
            bundle: root.path().join("portable.json"),
            state: root.path().to_path_buf(),
        };
        let original = json!({"vocabulary":["shared"],"dictation_processing":{
            "default_mode":{"name":"Global","vocabulary":["global"]},
            "modes":[{"name":"App","vocabulary":["app"]}]}});
        let cleared = json!({"dictation_processing":{
            "default_mode":{"name":"Global"},"modes":[{"name":"App"}]}});
        write(&paths.live, &cleared)?;
        execute(&paths, Operation::Capture { if_present: false })?;
        let bundle = read(&paths.bundle)?;
        for path in [
            "/vocabulary",
            "/dictation_processing/default_mode/vocabulary",
            "/dictation_processing/modes/0/vocabulary",
        ] {
            assert_eq!(bundle.pointer(path), Some(&json!([])));
        }
        // Another machine still has the old vocabulary and its old baseline.
        write(&paths.live, &original)?;
        let checkpoint = paths.state.join("baseline.json");
        write(&checkpoint, &HEX.live_preferences(&original)?)?;
        let sync = || Operation::Sync {
            dry_run: false,
            no_capture: true,
            force_apply: false,
            if_present: false,
        };
        execute(&paths, sync())?;
        assert_eq!(read(&paths.live)?, bundle);
        // Hex serializes all those empty lists back to absent fields.
        write(&paths.live, &cleared)?;
        let inode = fs::metadata(&checkpoint)?.ino();
        execute(&paths, sync())?;
        assert_eq!(read(&paths.live)?, cleared);
        assert_eq!(fs::metadata(&checkpoint)?.ino(), inode);
        Ok(())
    }

    #[test]
    fn sparse_mode_bundles_and_baselines_do_not_create_false_conflicts() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = Paths {
            live: root.path().join("settings.json"),
            bundle: root.path().join("portable.json"),
            state: root.path().to_path_buf(),
        };
        let bundle = |language| {
            json!({"ui_language":language,
            "dictation_processing":{"modes":[{"name":"App"}]}})
        };
        let mut live = bundle("fr");
        live["vocabulary"] = json!(["local"]);
        write(&paths.live, &live)?;
        write(&paths.bundle, &bundle("en"))?;
        let sync = || Operation::Sync {
            dry_run: false,
            no_capture: true,
            force_apply: false,
            if_present: false,
        };
        execute(&paths, sync())?;
        let checkpoint = paths.state.join("baseline.json");
        let mut base = read(&checkpoint)?;
        base.pointer_mut("/dictation_processing/modes/0")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("vocabulary");
        write(&checkpoint, &base)?;
        // Only the bundle changes; absent empty lists must not look like local edits.
        write(&paths.bundle, &bundle("fr"))?;
        execute(&paths, sync())?;
        assert_eq!(read(&paths.live)?["ui_language"], "fr");
        assert_eq!(read(&paths.live)?["vocabulary"], json!(["local"]));
        write(&paths.live, &live)?;
        let inode = fs::metadata(&checkpoint)?.ino();
        execute(&paths, sync())?;
        assert_eq!(read(&paths.live)?, live);
        assert_eq!(fs::metadata(&checkpoint)?.ino(), inode);
        Ok(())
    }
}
