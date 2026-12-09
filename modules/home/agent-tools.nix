{
  config,
  isNixOS,
  lib,
  pkgs,
  ...
}:
let
  skillsDir = ../../dotfiles/private_dot_config/opencode/skills;
  skillDirs = lib.filterAttrs (_: type: type == "directory") (builtins.readDir skillsDir);
  cfg = config.programs.agent-tools;
  # Hosts without desktop cleanup keep their own Trash policy, so every sweep
  # command there, not only the timer, defaults to these categories.
  desktopless = "workspaces,builds";
  sweepOnly = lib.optionalString (
    !cfg.sweepDesktop
  ) "export SWEEP_ONLY=\"\${SWEEP_ONLY-${desktopless}}\"\n";
in
{
  imports = [ ./agent-mcp.nix ];

  options.programs.agent-tools = {
    # Workstations only: Predator's Hermes brings its own Nix Claude Code.
    enable = lib.mkEnableOption "writable OpenCode, Codex, Claude Code and T3 installs";
    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.agent-tools.override { inherit isNixOS; };
      description = "Bootstrap and launchers for writable OpenCode, Codex, Claude Code and T3 installs.";
    };
  };
  options.programs.agent-tools.sweepDesktop = lib.mkEnableOption ''
    hourly pruning of old desktop Trash entries and package cache leftovers
    by `sweep auto`, beside workspaces and Cargo build directories
  '';

  config = lib.mkMerge [ {
    # Claude Code reads user memory and personal skills from ~/.claude, never
    # from ~/.agents. Link the same chezmoi-owned sources into place so every
    # agent reads one copy.
    home.file =
      {
        ".agents/skills" = {
          source = config.lib.file.mkOutOfStoreSymlink "${config.xdg.configHome}/opencode/skills";
          force = true;
        };
        ".claude/CLAUDE.md".source =
          config.lib.file.mkOutOfStoreSymlink "${config.xdg.configHome}/opencode/AGENTS.md";
      }
      // lib.mapAttrs' (name: _: lib.nameValuePair ".claude/skills/${name}" {
        source = config.lib.file.mkOutOfStoreSymlink "${config.xdg.configHome}/opencode/skills/${name}";
      }) skillDirs;
    home.packages = [
      # `sweep`: when agent workspaces get cleaned up, manual overrides, and the
      # hourly cleanup itself (`sweep auto`).
      (pkgs.writeShellScriptBin "sweep" ''
        ${sweepOnly}exec ${lib.getExe pkgs.host-tools} sweep "$@"
      '')
      # `deploy-plan`: which hosts a deploy changes (docs/deploy.md).
      (pkgs.writeShellScriptBin "deploy-plan" ''
        exec ${lib.getExe pkgs.host-tools} deploy-plan "$@"
      '')
    ];
    home.sessionPath = lib.mkBefore [ "${config.home.homeDirectory}/.local/bin" ];
    home.activation.agentToolsTimers = lib.hm.dag.entryAfter [ "reloadSystemd" ] ''
      if ${pkgs.systemd}/bin/systemctl --user show-environment >/dev/null 2>&1; then
        run ${pkgs.systemd}/bin/systemctl --user start --no-block \
          agent-tools-backups.timer sweep.timer
      fi
    '';
    systemd.user.services.agent-tools-backups = {
      Unit.Description = "Prune enrolled migration backups beyond retention";
      Service = {
        Type = "oneshot";
        ExecStart = "${lib.getExe pkgs.host-tools} agent-tools-backups prune";
        UMask = "0077";
      };
    };
    systemd.user.timers.agent-tools-backups = {
      Unit.Description = "Apply migration backup retention weekly";
      Timer = {
        OnCalendar = "weekly";
        Persistent = true;
      };
      Install.WantedBy = [ "timers.target" ];
    };
    # The only owner of agent workspace cleanup: T3's portable settings keep its
    # worktree cleanup off and leave it only logs and browser artifacts. It keeps
    # anything it cannot verify, and notifies once when an idle workspace holds
    # unsaved work or a run fails; the state directory remembers what it reported.
    systemd.user.services.sweep = {
      Unit.Description = "Remove idle agent workspaces, build directories, old Trash and cache leftovers";
      Service = {
        Type = "oneshot";
        ExecStart = "${lib.getExe pkgs.host-tools} sweep auto";
        StateDirectory = "sweep";
        Nice = 19;
        IOSchedulingClass = "idle";
        Environment = [
          # notify-send comes from the host; Nix supplies it where the host has none.
          "PATH=/run/current-system/sw/bin:/usr/bin:/bin:${lib.makeBinPath [ pkgs.libnotify pkgs.coreutils ]}"
          "DBUS_SESSION_BUS_ADDRESS=unix:path=%t/bus"
          "XDG_DATA_HOME=${config.xdg.dataHome}"
          "XDG_CACHE_HOME=${config.xdg.cacheHome}"
        ]
        ++ lib.optional (!cfg.sweepDesktop) "SWEEP_ONLY=${desktopless}";
      };
    };
    systemd.user.timers.sweep = {
      Unit.Description = "Run sweep cleanup hourly";
      Timer = {
        OnCalendar = "hourly";
        RandomizedDelaySec = "5m";
        Persistent = true;
      };
      Install.WantedBy = [ "timers.target" ];
    };
  }
  (lib.mkIf cfg.enable {
    home.file.".local/bin/t3-settings" = {
      source = "${cfg.package}/bin/t3-settings";
      force = true;
    };
    xdg.configFile = lib.genAttrs [ "opencode/plugins" "opencode/chunks" ] (path: {
      source = "${pkgs.opencode-extensions}/share/${path}";
      force = true;
    });
    # These launchers/bootstrap are immutable; native application releases stay
    # writable and existing self-updated installs are never replaced.
    home.packages = [ cfg.package ];
    home.activation.agentTools = lib.hm.dag.entryBetween [ "reloadSystemd" ] [ "writeBoundary" ] ''
      run ${lib.getExe cfg.package}
    '';
  }) ];
}
