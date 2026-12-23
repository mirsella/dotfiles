{ config, inputs, lib, pkgs, ... }:
{
  nixpkgs.hostPlatform = lib.mkDefault "x86_64-linux";
  nixpkgs.config.allowUnfree = true;
  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    min-free = 10 * 1024 * 1024 * 1024;
    max-free = 20 * 1024 * 1024 * 1024;
    auto-optimise-store = true;
    # Optional binary caches can be offline; Nix logs the failure and builds locally.
    fallback = true;
    # libcurl 8.24.0 stalls HTTP/2 substitutions that Nix pauses on a full
    # download buffer: https://github.com/curl/curl/issues/24411
    http2 = false;
  };
  nix.gc = {
    automatic = true;
    dates = "daily";
    options = "--delete-older-than 7d";
  };
  services.journald.settings.Journal.SystemMaxUse = "1G";
  hardware.enableRedistributableFirmware = true;

  networking.networkmanager.enable = true;
  time.timeZone = "Europe/Paris";
  i18n.defaultLocale = "en_US.UTF-8";
  i18n.extraLocaleSettings = {
    LC_MESSAGES = "en_GB.UTF-8";
    LC_NUMERIC = "fr_FR.UTF-8";
    LC_TIME = "en_GB.UTF-8";
    # Chromium uses LANGUAGE for its default date and time formatting.
    LANGUAGE = "en_GB:en_US";
  };

  # Nix owns accounts: passwd changes revert on rebuild, and the password below comes from
  # pass-cli ("mirsella@predator").
  users.mutableUsers = false;
  users.users.mirsella = {
    isNormalUser = true;
    linger = true;
    shell = pkgs.nushell;
    extraGroups = [ "wheel" "networkmanager" "podman" "libvirtd" ];
    hashedPassword = "$6$u95TjqJ3iGNjVYkK$uZJx66pXAgvJmSXtNR7oY4dAOUSMyDJVm5CxxDzQnRCu1YTf1bJAkEoKn3VzqdyTWyt7MOBdRxY8DHGdZdLZZ0";
    openssh.authorizedKeys.keyFiles = [
      ./ssh/laptop.pub
      ./ssh/main.pub
      ./ssh/phone.pub
    ];
  };
  security.sudo.wheelNeedsPassword = false;

  services = {
    openssh = {
      enable = true;
      openFirewall = true;
      hostKeys = [
        {
          type = "mldsa44-ed25519";
          path = "/etc/ssh/ssh_host_mldsa44_ed25519_key";
        }
        {
          # Predator uses this key for SOPS and recovery SSH.
          type = "ed25519";
          path = "/etc/ssh/ssh_host_ed25519_key";
        }
      ];
      settings = {
        AllowAgentForwarding = false;
        PasswordAuthentication = false;
        KbdInteractiveAuthentication = false;
        PermitRootLogin = "no";
      };
    };
    fail2ban = {
      enable = true;
      maxretry = 3;
      bantime = "1m";
      # First failure costs a minute; each return doubles from five minutes.
      bantime-increment = {
        enable = true;
        maxtime = "1w";
        formula = "ban.Time * (1 if ban.Count <= 0 else 5 * (1 << (ban.Count - 1)))";
      };
      # The module already trusts loopback; only the LAN needs adding.
      ignoreIP = [ "192.168.1.0/24" ];
      jails = {
        DEFAULT.settings.findtime = "10m";
        sshd.settings.enabled = true;
      };
    };
    envfs.enable = true;
    fwupd.enable = true;
    bootvine.enable = true;
  };

  # Run prebuilt binaries (sfw firewall, npm/npx native packages) on every
  # NixOS host: nix-ld provides the /lib64 loader plus the default C/C++/ssl
  # runtime libs. The sfw package in hosts/predator/home.nix depends on this.
  programs.nix-ld.enable = true;

  virtualisation.podman = {
    enable = true;
    dockerCompat = true;
    dockerSocket.enable = true;
    defaultNetwork.settings.dns_enabled = true;
  };

  home-manager = {
    useGlobalPkgs = true;
    useUserPackages = true;
    extraSpecialArgs = { inherit inputs; };
    users.mirsella.imports = [ ../home/common ];
  };

  # PAM sets these for every session, like arch/maintenance/pam_env.conf on Arch.
  environment.sessionVariables = {
    CARGO_HOME = "$HOME/.local/share/cargo";
    RUSTUP_HOME = "$HOME/.local/share/rustup";
  };

  environment.systemPackages = with pkgs; [
    vim git ffmpeg imagemagick ntfs3g curl wget htop lm_sensors efibootmgr sops
    host-tools
  ];
}
