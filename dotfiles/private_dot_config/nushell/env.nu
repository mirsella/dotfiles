# T3's boot service can start before Plasma imports its display environment.
# Preserve explicit displays, including an inherited Wayland socket.
if ($env.T3_BOOT_SERVICE_UNIT? | is-not-empty) {
  let missing = [DISPLAY WAYLAND_DISPLAY XAUTHORITY XDG_RUNTIME_DIR XDG_SESSION_TYPE]
    | where {|name|
      (($env | get --optional $name | is-empty)
        and ($name != 'WAYLAND_DISPLAY' or ($env.WAYLAND_SOCKET? | is-empty)))
    }
  if 'DISPLAY' in $missing or 'WAYLAND_DISPLAY' in $missing {
    let session = (^systemctl --user show-environment --output=json | complete)
    if $session.exit_code != 0 {
      print --stderr $"Failed to read the desktop environment for T3: ($session.stderr | str trim)"
    } else {
      $session.stdout | from json
      | select --optional ...$missing | compact --empty | load-env
    }
  }
}

let android_home = ($env.ANDROID_HOME? | default $"($env.HOME)/.local/share/android/sdk")
let cargo_home = ($env.CARGO_HOME? | default $"($env.HOME)/.local/share/cargo")
let go_path = ($env.GOPATH? | default $"($env.HOME)/.local/share/go")
let gem_home = ($env.GEM_HOME? | default $"($env.HOME)/.local/share/gem")
let pnpm_home = ($env.PNPM_HOME? | default $"($env.HOME)/.local/share/pnpm")
let xdg_cache_home = ($env.XDG_CACHE_HOME? | default $"($env.HOME)/.cache")
let local_bin = $"($env.HOME)/.local/bin"

# SSH logins skip environment.d, so tools started from them (including T3 and its
# agents) would miss the Android SDK and use the system gem path. PAM sets the
# Cargo and rustup homes everywhere except Termux, which has no PAM.
$env.ANDROID_HOME = $android_home
$env.CARGO_HOME = $cargo_home
$env.RUSTUP_HOME = ($env.RUSTUP_HOME? | default $"($env.HOME)/.local/share/rustup")
$env.GEM_HOME = $gem_home

# Writable agent installs must take precedence over system packages.
$env.PATH = [$local_bin] ++ ($env.PATH | where {|path| $path != $local_bin })

# Drop missing inherited terminfo paths; empty entries request the system database.
if ($env.TERMINFO_DIRS? | is-not-empty) {
  let terminfo_dirs = ($env.TERMINFO_DIRS
    | split row (char esep)
    | where {|dir| $dir == '' or ($dir | path exists) })
  if ($terminfo_dirs | is-empty) {
    hide-env TERMINFO_DIRS
  } else {
    $env.TERMINFO_DIRS = ($terminfo_dirs | str join (char esep))
  }
}

let cargo_bin = $"($cargo_home)/bin"
if not ($cargo_bin in $env.PATH) {
  $env.PATH = [$cargo_bin] ++ $env.PATH
}

$env.GTRASH_HOME_TRASH_FALLBACK_COPY = "true"
$env.COPILOT_ALLOW_ALL = "true"

for path in ([
  $"($android_home)/platform-tools"
  $"($android_home)/emulator"
  $"($android_home)/cmdline-tools/latest/bin"
] | reverse) {
  if not ($path in $env.PATH) {
    $env.PATH = [$path] ++ $env.PATH
  }
}

for path in [
  $"($env.HOME)/.nix-profile/bin"
  $"($gem_home)/bin"
  $"($env.HOME)/.local/share/npm/bin"
  $"($go_path)/bin"
  $"($xdg_cache_home)/.bun/bin"
  $"($pnpm_home)/bin"
  $pnpm_home
] {
  if not ($path in $env.PATH) {
    $env.PATH = $env.PATH ++ [$path]
  }
}

# Hosts without an Android SDK, such as Termux, need no NDK environment.
if ($env.ANDROID_HOME | path exists) {
  let android_ndk_roots = (glob $"($env.ANDROID_HOME)/ndk/*" | sort --natural | reverse)

  if (($android_ndk_roots | length) > 0) {
    let latest_android_ndk_root = ($android_ndk_roots | first)
    $env.ANDROID_NDK_HOME = $latest_android_ndk_root
    $env.ANDROID_NDK_ROOT = $latest_android_ndk_root
    $env.NDK_HOME = $latest_android_ndk_root
  } else {
    print --stderr $"No Android NDK found under '($env.ANDROID_HOME)/ndk'; unsetting Android NDK environment"
    hide-env --ignore-errors ANDROID_NDK_HOME ANDROID_NDK_ROOT NDK_HOME
  }
}
