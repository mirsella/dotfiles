# Upgrade system packages, then everything installed globally outside them.
#
# Runs every step even if one fails, then errors with the list of failures.
# Agent CLIs (OpenCode, Codex, Claude, T3) and Sleev keep their own updaters,
# since upgrading them can interrupt running sessions. Copies that pacman owns
# are still upgraded with the system.
def system_upgrade [] {
  # npm, pnpm and bun locate global packages with these; SSH logins lack them.
  load-env {
    XDG_DATA_HOME: ($env.XDG_DATA_HOME? | default ($env.HOME | path join .local share))
    XDG_CACHE_HOME: ($env.XDG_CACHE_HOME? | default ($env.HOME | path join .cache))
  }
  # The default is /tmp, which is in RAM.
  let cargo_temp = ($env.XDG_CACHE_HOME | path join cargo-update)

  let steps = [
    [name needs run];
    [system [paru] {|| ^paru -Syu --noconfirm }]
    [rustup [rustup] {|| ^rustup update }]
    # Use Arch's cargo-update: the crates.io build of 22.1.8 lacks HTTPS for git
    # packages (https://github.com/nabijaczleweli/cargo-update/issues/350).
    [cargo [cargo-install-update] {||
      mkdir $cargo_temp
      try {
        let log = ($cargo_temp | path join output.log)
        ^cargo install-update -agid --locked --temp-dir $cargo_temp | tee { save --raw --force $log }
        # It reports a repository it cannot check as "git error", needing no
        # update, and still exits 0.
        if (open --raw $log | decode utf-8) =~ 'git error:' {
          error make --unspanned { msg: "could not check some git packages, see the table above" }
        }
      } finally {
        %rm --recursive --force --permanent $cargo_temp
      }
    }]
    [npm [npm sfw] {||
      let packages = (^npm ls --global --depth=0 --json | from json
        | get --optional dependencies | default {} | columns | where $it != sleev)
      if ($packages | is-not-empty) { ^sfw npm update --global ...$packages }
    }]
    [pnpm [pnpm sfw] {|| ^sfw pnpm update --global --latest }]
    [bun [bun sfw] {||
      # Bun fails when nothing was ever installed globally.
      let listed = (^bun pm ls --global | complete)
      if $listed.exit_code == 0 and not ($listed.stdout =~ '\(0 installed\)') {
        ^sfw bun update --global --latest
      }
    }]
    [uv [uv] {|| ^uv tool upgrade --all }]
    [pipx [pipx] {|| ^pipx upgrade-all }]
    [gh [gh] {|| ^gh extension upgrade --all }]
    # Plugins must match the installed Nushell, which this shell may predate.
    [nu-plugins [nu rustup] {|| ^nu --login --commands nu-plugins-update }]
  ]

  mut failed = []
  for step in $steps {
    let missing = ($step.needs | where {|tool| which --all $tool | where type == external | is-empty })
    if ($missing | is-not-empty) {
      print $"(ansi yellow)== ($step.name): skipped, no ($missing | str join ', ')(ansi reset)"
      continue
    }
    print $"(ansi cyan)== ($step.name)(ansi reset)"
    let problem = (try { do $step.run; null } catch {|err| $err.msg })
    if $problem != null {
      print --stderr $"(ansi red)($step.name) failed: ($problem)(ansi reset)"
      $failed ++= [$step.name]
    }
  }

  if ($failed | is-not-empty) {
    error make --unspanned { msg: $"system_upgrade: failed steps: ($failed | str join ', ')" }
  }
  print $"(ansi green)Everything is up to date.(ansi reset)"
}
