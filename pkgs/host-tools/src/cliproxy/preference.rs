use super::{pace::Routing, util};
use anyhow::{Result, bail, ensure};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{path::Path, process::Command};

// Only this value crosses the SSH connection. Never sync a credential,
// priority, cooldown, or even a local account name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Choice {
    pub mode: Routing,
    changed: i64,
    origin: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Sync {
    #[default]
    Pending,
    Off,
    Offline,
    PeerOff,
    Connected,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Preference {
    pub choice: Choice,
    pub sync: Sync,
}

impl Preference {
    pub fn read(dir: &Path) -> Result<Self> {
        let path = dir.join("claude-routing.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Current(Preference),
            Legacy(Routing),
        }
        Ok(match serde_json::from_slice(&std::fs::read(path)?)? {
            Stored::Current(p) => p,
            Stored::Legacy(mode) => Self {
                choice: Choice {
                    mode,
                    ..Choice::default()
                },
                ..Self::default()
            },
        })
    }

    pub fn shared(&self) -> Option<&Choice> {
        (self.sync != Sync::Off).then_some(&self.choice)
    }

    fn accept(&mut self, peer: Option<Choice>) {
        if self.sync == Sync::Off {
            return;
        }
        if let Some(choice) = peer {
            if (choice.changed, &choice.origin) > (self.choice.changed, &self.choice.origin) {
                self.choice = choice;
            }
            self.sync = Sync::Connected;
        } else {
            self.sync = Sync::PeerOff;
        }
    }

    pub fn update(&mut self, mode: Option<Routing>, sync: Option<bool>) -> Result<()> {
        if let Some(enabled) = sync {
            self.sync = if enabled { Sync::Pending } else { Sync::Off };
        }
        if let Some(mode) = mode {
            self.choice = Choice {
                mode,
                changed: Utc::now().timestamp_millis().max(self.choice.changed + 1),
                origin: crate::monitoring::hostname()?,
            };
        } else if self.sync != Sync::Off {
            match peer_choice() {
                Ok(peer) => self.accept(peer),
                Err(error) => {
                    if self.sync != Sync::Offline {
                        eprintln!("Pace: keeping local routing until peer reconnects: {error:#}");
                    }
                    self.sync = Sync::Offline;
                }
            }
        }
        Ok(())
    }
}

fn peer_choice() -> Result<Option<Choice>> {
    let peer = match crate::monitoring::hostname()?.as_str() {
        "main" => "laptop",
        "laptop" => "main",
        _ => bail!("no configured routing peer"),
    };
    // Export is an atomic read without the routing lock: simultaneous pulls
    // cannot deadlock. A sleeping peer must not delay local quota handling.
    let output = Command::new("/usr/bin/timeout")
        .args([
            "6s",
            "/usr/bin/ssh",
            "-nT",
            "-oBatchMode=yes",
            "-oConnectTimeout=3",
            "-oStrictHostKeyChecking=yes",
            peer,
            "~/.nix-profile/bin/host-tools cliproxy-route-claude --export",
        ])
        .output()?;
    ensure!(
        output.status.success(),
        "{peer} sync exited {}",
        output.status
    );
    let remote: Option<Choice> = serde_json::from_slice(&output.stdout)?;
    if let Some(choice) = &remote {
        ensure!(
            matches!(choice.origin.as_str(), "" | "main" | "laptop")
                && (0..=Utc::now().timestamp_millis() + 60_000).contains(&choice.changed),
            "invalid routing version from {peer}"
        );
    }
    Ok(remote)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_edits_converge_and_local_only_edits_stay_private() {
        let mut a = Preference::default();
        let mut b = Preference::default();
        a.choice = Choice {
            mode: Routing::MaxFirst,
            changed: 100,
            origin: "main".into(),
        };
        b.choice = Choice {
            mode: Routing::UltraFirst,
            changed: 100,
            origin: "laptop".into(),
        };
        a.accept(b.shared().cloned());
        b.accept(a.shared().cloned());
        assert_eq!(a.choice, b.choice);
        b.sync = Sync::Off;
        b.choice.mode = Routing::SoonestReset;
        b.accept(a.shared().cloned());
        assert_eq!(b.choice.mode, Routing::SoonestReset);
        assert!(b.shared().is_none());
        a.accept(b.shared().cloned());
        assert_eq!(a.sync, Sync::PeerOff);
        assert_eq!(a.choice.mode, Routing::MaxFirst);
    }
}
