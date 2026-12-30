# Hex 4 beta, rewritten in Blood. Replaces Hex 3 (hex.nix) on hosts that enable it.
{ config, lib, pkgs, ... }:
let
  executable = lib.getExe pkgs.blood-hex;
  home = "${config.home.homeDirectory}/.blood-hex";
  hex3 = "${config.xdg.dataHome}/hex";

  # Convert the same portable preferences T3 uses, then add those that only
  # Blood Hex has, captured from the app. Only the settings rows leave this
  # isolated build; history and device choices stay on the host.
  preferences = pkgs.runCommand "blood-hex-settings.json" { } ''
    export HOME="$PWD" BLOOD_HEX_HOME="$PWD/profile"
    mkdir profile legacy
    ln -s ${../../../dotfiles/private_dot_config/hex/private_portable-settings.json} legacy/settings.json
    ${executable} --import-hex "$PWD/legacy"
    set_value() { ${executable} --setting "$1" "$2"; }
    set_value model_lang en
    set_value history_retention 7d
    set_value spoken_symbols_enabled true
    set_value stop_phrase_enabled true
    set_value stop_phrase_text "stop dictation"
    ${pkgs.sqlite}/bin/sqlite3 -readonly profile/history.sqlite \
      "select json_group_object(key,value) from settings where key != 'compute_device'" > converted.json
    ${lib.getExe pkgs.jq} -s add converted.json ${./blood-hex-settings.json} > "$out"
  '';

  # Import this machine's old history once, without changing Hex 3's files.
  firstRun = pkgs.writeShellApplication {
    name = "blood-hex-first-run";
    runtimeInputs = [ pkgs.coreutils pkgs.sqlite ];
    text = ''
      [[ -e ${home}/history.sqlite ]] && exit 0
      staging=$(mktemp -d ${home}.import.XXXXXX)
      trap 'rm -rf "$staging"' EXIT
      export BLOOD_HEX_HOME=$staging
      ${executable} --import-hex ${hex3}
      # Its last page asks for a macOS permission and cannot be finished on Linux.
      ${executable} --setting onboarding_done true
      # Not a --setting key. Without it Blood Hex prefers Parakeet when present.
      sqlite3 "$staging/history.sqlite" \
        "insert or replace into settings (key, value) values ('model_path', '${hex3}/models/cohere-transcribe-2.0-Q8_0.gguf')"
      mkdir -p ${home}
      cp -a "$staging/." ${home}/
    '';
  };

  desktop = pkgs.makeDesktopItem {
    name = "blood-hex";
    desktopName = "Blood Hex";
    comment = "Local voice dictation";
    # Opens Settings when the service is already running.
    exec = executable;
    icon = "${pkgs.blood-hex}/share/icons/hicolor/512x512/apps/blood-hex.png";
    categories = [ "Utility" "Accessibility" ];
  };
in
{
  options.workstation.bloodHex.enable = lib.mkEnableOption "Blood Hex instead of Hex 3";

  config = lib.mkIf config.workstation.bloodHex.enable {
    home.packages = [ pkgs.blood-hex ];
    xdg.dataFile."applications/blood-hex.desktop".source = "${desktop}/share/applications/blood-hex.desktop";

    # Keeps the app's Launch at Login toggle from adding a second launcher.
    xdg.configFile."autostart/hex.desktop".text = ''
      [Desktop Entry]
      Type=Application
      Name=Blood Hex (started by Home Manager's blood-hex.service)
      Hidden=true
    '';

    systemd.user.services.blood-hex = {
      Unit = {
        Description = "Blood Hex voice dictation";
        After = [ "graphical-session.target" ];
        PartOf = [ "graphical-session.target" ];
        StartLimitIntervalSec = 60;
        StartLimitBurst = 5;
      };
      Service = {
        Type = "exec";
        ExecStartPre = [
          (lib.getExe firstRun)
          "${lib.getExe pkgs.host-tools} blood-hex-settings ${home} ${preferences}"
        ];
        # On Wayland it reads shortcuts from /dev/input, which needs the input
        # group. The user manager lingers across logins, so it gains a new group
        # only after a reboot; newgrp reads the group database instead.
        ExecStart = "/usr/bin/newgrp input -c 'exec ${executable}'";
        Restart = "on-failure";
        RestartSec = 3;
        TimeoutStartSec = 60;
        UMask = "0077";
      };
      Install.WantedBy = [ "graphical-session.target" ];
    };
  };
}
