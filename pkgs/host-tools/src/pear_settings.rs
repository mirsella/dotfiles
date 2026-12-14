//! Pear Desktop (YouTube Music) keeps settings, window state and plugin
//! credentials in one electron-store file that it rereads on every access.
//! Only app options and plugin preferences cross machines; window geometry,
//! the last URL, the saved volume, themes, the proxy, folders, output devices,
//! API server secrets and scrobbler tokens stay on each device.
use crate::portable_settings::{self, App, Operation, Paths, xdg};
use anyhow::Result;
use serde_json::Value;

const PEAR: App = App {
    name: "Pear Desktop",
    command: "pear-settings",
    allowlist: include_str!("pear-settings-allowlist.json"),
    special,
    check: |_| Ok(()),
    export: |_| {},
    normalize: |_| {},
};

// The synced-lyrics menu stores either one placeholder or a cycle of them.
fn special(definition: &str, value: &Value) -> Option<Value> {
    (definition == "lyricsText"
        && value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)))
    .then(|| value.clone())
}

pub fn run(action: Operation) -> Result<()> {
    let config = xdg("XDG_CONFIG_HOME", ".config")?;
    let paths = Paths {
        live: config.join("YouTube Music/config.json"),
        bundle: config.join("pear-desktop/portable-settings.json"),
        state: xdg("XDG_STATE_HOME", ".local/state")?.join("pear-settings"),
    };
    portable_settings::run(&PEAR, &paths, action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portable_settings::{execute, parse, write};
    use serde_json::json;
    use std::fs;

    #[test]
    fn keeps_credentials_and_device_state_out_of_the_bundle() -> Result<()> {
        let live = json!({
            "window-size": {"width": 1280}, "url": "https://music.youtube.com/watch?v=x",
            "__internal__": {"migrations": {"version": "3.12.1"}},
            "options": {"overrideUserAgent": false, "proxy": "http://user:pass@host",
                "themes": ["/home/me/theme.css"], "hideMenuWarned": true},
            "plugins": {
                "precise-volume": {"enabled": true, "steps": 1, "savedVolume": 35},
                "api-server": {"enabled": true, "port": 26538, "secret": "s",
                    "authorizedClients": ["c"], "certPath": "/key"},
                "scrobbler": {"enabled": true, "scrobblers": {
                    "lastfm": {"enabled": true, "sessionKey": "k", "token": "t"}}},
                "downloader": {"enabled": false, "downloadFolder": "/music",
                    "downloadOnFinish": {"enabled": true, "folder": "/music"}},
                "custom-output-device": {"enabled": true, "output": "id", "devices": {"id": "DAC"}},
                "picture-in-picture": {"enabled": true, "isInPiP": true, "pip-position": [1, 2]},
                "future-plugin": {"enabled": true, "token": "t"},
                "sponsorblock": {"enabled": true, "categories": ["sponsor"]},
                "synced-lyrics": {"enabled": true, "defaultTextString": ["•", "••", "•••"]}
            }
        });
        assert_eq!(
            PEAR.portable(&live)?,
            json!({
                "options": {"overrideUserAgent": false},
                "plugins": {
                    "precise-volume": {"enabled": true, "steps": 1},
                    "api-server": {"enabled": true, "port": 26538},
                    "scrobbler": {"enabled": true, "scrobblers": {"lastfm": {"enabled": true}}},
                    "downloader": {"enabled": false, "downloadOnFinish": {"enabled": true}},
                    "custom-output-device": {"enabled": true},
                    "picture-in-picture": {"enabled": true},
                    "future-plugin": {"enabled": true},
                    "sponsorblock": {"enabled": true, "categories": ["sponsor"]},
                    "synced-lyrics": {"enabled": true, "defaultTextString": ["•", "••", "•••"]}
                }
            })
        );
        let lyrics = json!({"plugins": {"synced-lyrics": {"defaultTextString": "♪"}}});
        assert_eq!(PEAR.portable(&lyrics)?, lyrics);
        for invalid in [
            json!({"plugins": {"video-toggle": true}}),
            json!({"plugins": {"synced-lyrics": {"defaultTextString": [{"x": 1}]}}}),
        ] {
            assert!(PEAR.portable(&invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn sync_applies_preferences_and_keeps_window_and_volume() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = Paths {
            live: root.path().join("config.json"),
            bundle: root.path().join("portable.json"),
            state: root.path().to_path_buf(),
        };
        let live = json!({"window-maximized": true,
            "options": {"overrideUserAgent": true, "tray": true},
            "plugins": {"precise-volume": {"enabled": true, "savedVolume": 35},
                "do-not-track": {"enabled": true}}});
        write(&paths.live, &live)?;
        write(
            &paths.bundle,
            &json!({"options": {"overrideUserAgent": false},
                "plugins": {"precise-volume": {"enabled": true}, "sponsorblock": {"enabled": true}}}),
        )?;
        let sync = Operation::Sync {
            dry_run: false,
            no_capture: true,
            force_apply: false,
            if_present: false,
        };
        execute(&PEAR, &paths, sync)?;
        let synced = parse(&paths.live, &fs::read(&paths.live)?)?;
        assert_eq!(
            synced,
            json!({"window-maximized": true,
                "options": {"overrideUserAgent": false, "tray": true},
                "plugins": {"precise-volume": {"enabled": true, "savedVolume": 35},
                    "do-not-track": {"enabled": true}, "sponsorblock": {"enabled": true}}})
        );
        Ok(())
    }
}
